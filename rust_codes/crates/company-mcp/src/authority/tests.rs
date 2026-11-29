use super::*;
use axum::{routing::get, Form};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use std::collections::HashMap;
use std::io::Write;
use std::process::{Command as Process, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn keys() -> (EncodingKey, Value) {
    let info = Process::new("openssl")
        .args([
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
        ])
        .output()
        .unwrap();
    assert!(info.status.success());
    let key = EncodingKey::from_rsa_pem(&info.stdout).unwrap();
    let mut child = Process::new("openssl")
        .args(["rsa", "-noout", "-modulus"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&info.stdout).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let hex = std::str::from_utf8(&output.stdout)
        .unwrap()
        .trim()
        .strip_prefix("Modulus=")
        .unwrap();
    let n = hex
        .as_bytes()
        .chunks(2)
        .map(|v| u8::from_str_radix(std::str::from_utf8(v).unwrap(), 16).unwrap())
        .collect::<Vec<_>>();
    let jwks = json!({"keys":[{"kty":"RSA","alg":"RS256","kid":"test-key","use":"sig","e":"AQAB","n":URL_SAFE_NO_PAD.encode(n)}]});
    (key, jwks)
}
struct Idp {
    jwks: Value,
    active: AtomicBool,
    calls: AtomicUsize,
}
async fn jwks(State(s): State<Arc<Idp>>) -> Json<Value> {
    Json(s.jwks.clone())
}
async fn introspect(
    State(s): State<Arc<Idp>>,
    headers: axum::http::HeaderMap,
    Form(fields): Form<HashMap<String, String>>,
) -> Json<Value> {
    assert_eq!(headers["authorization"], "Basic Y29uZmlkZW50aWFsOnRlc3Q=");
    assert_eq!(fields["token_type_hint"], "access_token");
    s.calls.fetch_add(1, Ordering::Relaxed);
    Json(json!({"active":s.active.load(Ordering::Relaxed),"sub":"subject","client_id":"client"}))
}
fn command(action: Action, tool: Option<&str>, args: Value) -> Command {
    Command {
        protocol: 1,
        action,
        tool: tool.map(str::to_owned),
        arguments: args.as_object().unwrap().clone(),
        output: None,
    }
}

#[tokio::test]
#[ignore = "uses the isolated PostgreSQL prepared by company-agent/tests/postgres-contract.sh"]
async fn postgres_authority_contract() {
    let private = tempfile::tempdir().unwrap();
    let input = private.path().join("fixture.docx");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&input).unwrap());
    zip.start_file(
        "word/document.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:t>verified native</w:t></w:p></w:document>"#).unwrap();
    zip.finish().unwrap();
    let office = pdf::office(&input, "docx", 0, 10).await.unwrap();
    assert_eq!(office["blocks"][0]["text"], "verified native");
    let dsn = env::var("COMPANY_AGENT_TEST_DSN").unwrap();
    let db = pool(&dsn, "company_agent_test").await.unwrap();
    let eip = pool(&dsn, "eip_test").await.unwrap();
    let webui = pool(&dsn, "public").await.unwrap();
    sqlx::query("CREATE TABLE \"user\"(id text PRIMARY KEY,role text NOT NULL,oauth json)")
        .execute(&webui)
        .await
        .unwrap();
    sqlx::query("INSERT INTO \"user\" VALUES('alice','user',$1)")
        .bind(json!({"oidc":{"sub":"subject"}}))
        .execute(&webui)
        .await
        .unwrap();
    sqlx::query("INSERT INTO accounts(owner,identity,generation,enabled,next_run) VALUES('alice','identity','generation-1',true,0)")
        .execute(&eip).await.unwrap();
    let (key, jwkset) = keys();
    let idp = Arc::new(Idp {
        jwks: jwkset,
        active: AtomicBool::new(true),
        calls: AtomicUsize::new(0),
    });
    let fake = Router::new()
        .route(
            "/api/v1/auths/",
            get(|headers: axum::http::HeaderMap| async move {
                let owner = match headers.get("cookie").and_then(|v| v.to_str().ok()) {
                    Some("session=alice") => "alice",
                    Some("session=bob") => "bob",
                    _ => return StatusCode::UNAUTHORIZED.into_response(),
                };
                Json(json!({"id":owner,"role":"user"})).into_response()
            }),
        )
        .route("/protocol/openid-connect/certs", get(jwks))
        .route(
            "/protocol/openid-connect/token/introspect",
            post(introspect),
        )
        .with_state(idp.clone());
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", socket.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(socket, fake).await.unwrap() });
    let origin = "https://company.example";
    let resource = format!("{origin}/company-mcp");
    let cfg = Settings {
        issuer: issuer.clone(),
        origin: origin.into(),
        resource: resource.clone(),
        hosts: vec!["company.example".into()],
        clients: vec!["client".into()],
        networks: vec!["127.0.0.0/8".parse().unwrap()],
        port: 18090,
    };
    let verifier = Verifier::new(
        &issuer,
        &format!("{issuer}/protocol/openid-connect/certs"),
        &resource,
        "RS256",
        Duration::from_secs(120),
        Duration::from_secs(5),
    )
    .unwrap();
    let (_nas_key, nas_config) = nas_contract::fixture(&db).await;
    let (_eip_key, netask, eip_reads) = eip_contract::fixture(&eip).await;
    let mut app = Arc::new(Authority {
        webui_origin: issuer.parse().unwrap(),
        max_pending: 500,
        max_pending_per_user: 20,
        eip_ack: true,
        netask,
        nas: nas_config,
        cfg,
        db: db.clone(),
        eip,
        webui,
        schema: "company_agent_test".into(),
        verifier,
        http: reqwest::Client::builder().no_proxy().build().unwrap(),
        key: b"internal".to_vec(),
        client_id: "confidential".into(),
        client_secret: "test".into(),
        catalog: Catalog::load().unwrap(),
        adapter: Some(
            Backend::new(
                "http://127.0.0.1:1/internal/company-mcp".parse().unwrap(),
                "internal".into(),
            )
            .unwrap(),
        ),
    });
    // A different issuer/client/tool contract cannot make the private authority ready.
    let handshake = serde_json::to_vec(&json!([
        1,
        app.cfg.resource,
        app.cfg.issuer,
        app.cfg.clients,
        app.catalog.digest
    ]))
    .unwrap();
    let digest = format!("{:x}", sha2::Sha256::digest(handshake));
    let hash = sha2::Sha256::digest(format!("{}:rust_worker:mcp_analysis:{digest}", app.schema));
    let lease_key = i64::from_be_bytes(hash[..8].try_into().unwrap());
    let mut ready = app.db.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(lease_key)
        .execute(&mut *ready)
        .await
        .unwrap();
    let meta = app
        .dispatch(
            serde_json::from_value(json!({"protocol":1,"action":"health"})).unwrap(),
            "",
        )
        .await
        .unwrap();
    assert_eq!(meta["tools"], app.catalog.digest);
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(lease_key)
        .execute(&mut *ready)
        .await
        .unwrap();
    drop(ready);
    Arc::get_mut(&mut app).unwrap().adapter = None;
    let health = || serde_json::from_value(json!({"protocol":1,"action":"health"})).unwrap();
    assert!(matches!(
        app.dispatch(health(), "").await,
        Err(Error::Unavailable)
    ));
    Arc::get_mut(&mut app).unwrap().eip_ack = false;
    assert_eq!(
        app.dispatch(health(), "").await.unwrap()["tools"],
        app.catalog.digest
    );
    Arc::get_mut(&mut app).unwrap().eip_ack = true;
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-key".into());
    let claims = json!({"iss":issuer,"sub":"subject","aud":resource,"azp":"client","exp":now()+240,"iat":now(),"scope":"company.resources","typ":"Bearer"});
    let token = jsonwebtoken::encode(&header, &claims, &key).unwrap();
    let mut wrong = claims.clone();
    wrong["aud"] = json!("a-different-resource");
    let bad = jsonwebtoken::encode(&header, &wrong, &key).unwrap();
    assert!(matches!(
        app.identity(&bad).await,
        Err(Error::Authentication)
    ));
    assert_eq!(idp.calls.load(Ordering::Relaxed), 0);
    let access = app
        .dispatch(command(Action::Authorize, None, json!({})), &token)
        .await
        .unwrap();
    assert_eq!(access["owner"], "alice");
    let prepare = || {
        command(
            Action::Execute,
            Some("workspace_prepare"),
            json!({"request_id":"表單😀"}),
        )
    };
    let created = app.dispatch(prepare(), &token).await.unwrap();
    assert_eq!(created, app.dispatch(prepare(), &token).await.unwrap());
    assert_eq!(
        created["workspace"],
        "4f49cfd018b2b20e761dfcf948d7ab24998d1069a82d9298cb253ad1e3dff94c"
    );
    eip_contract::check(&app, &token, &created["workspace"], &eip_reads).await;
    nas_contract::check(&app, &token, &created["workspace"]).await;
    let event = json!({"subject":"研討","start_date":"2026-11-28","end_date":"2026-11-28","all_day":false,"start_time":"09:15","end_time":"10:30"});
    let draft = |es: Value| {
        command(
            Action::Execute,
            Some("calendar_plan_prepare"),
            json!({"workspace":created["workspace"],"events":es}),
        )
    };
    let preview = app.dispatch(draft(json!([event])), &token).await.unwrap();
    assert_eq!(preview["events"][0]["start_weekday"], "星期六");
    assert_eq!(preview["status"], "prepared_not_written");
    assert_eq!(
        preview,
        app.dispatch(draft(json!([event])), &token).await.unwrap()
    );
    assert!(app
        .dispatch(draft(json!([event, event])), &token)
        .await
        .is_err());
    let (data,revision):(Vec<u8>,String)=sqlx::query_as("SELECT a.data,c.revision FROM artifacts a JOIN eip_calendar_sources c ON c.job=a.job AND c.artifact=a.id AND c.owner=a.owner WHERE a.owner='alice' AND a.id=$1").bind(preview["files"][0]["id"].as_str()).fetch_one(&db).await.unwrap();
    assert_eq!(revision, "generation-1");
    let csv = String::from_utf8(data).unwrap();
    assert!(csv.starts_with('\u{feff}'));
    assert!(csv.contains(r#""研討","2026/11/28","","09:15","2026/11/28","","10:30""#));
    let id = Uuid::new_v4().to_string();
    let bytes = b"alice content";
    let sha = format!("{:x}", Sha256::digest(bytes));
    sqlx::query("INSERT INTO artifacts(id,job,owner,name,sha,data) VALUES($1,$2,'alice','sample.txt',$3,$4)").bind(&id).bind(created["workspace"].as_str().unwrap()).bind(&sha).bind(bytes.as_slice()).execute(&db).await.unwrap();
    let args = json!({"workspace":created["workspace"],"artifact":id});
    let result = app
        .dispatch(
            command(Action::Execute, Some("artifact_get"), args.clone()),
            &token,
        )
        .await
        .unwrap();
    assert_eq!(result["sha256"], sha);
    let browser = browser::routes().with_state(app.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, browser).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let status = http
        .get(format!("{base}/agents/mcp/status"))
        .header("cookie", "session=alice")
        .send()
        .await
        .unwrap();
    assert_eq!(status.status(), 200);
    assert_eq!(
        status.json::<Value>().await.unwrap()["clients"][0]["enabled"],
        true
    );
    let handle = "a".repeat(32);
    let queued = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM web_jobs WHERE kind='mcp_analysis' AND owner='alice'",
        )
        .fetch_one(&db)
    };
    let args2 = json!({"workspace":created["workspace"],"request_id":"paid-prep","handles":[handle],"instruction":"整理附件"});
    let prep = || {
        command(
            Action::Execute,
            Some("document_analysis_prepare"),
            args2.clone(),
        )
    };
    assert!(matches!(
        app.dispatch(prep(), &token).await,
        Err(Error::Denied("resource_unavailable", _))
    ));
    sqlx::query("INSERT INTO eip_sources(owner,job,handle,revision,payload) VALUES('alice',$1,$2,'generation-1',$3)")
        .bind(&created["workspace"].as_str().unwrap()).bind(&handle).bind(json!({"kind":"attachment"}).to_string()).execute(&db).await.unwrap();
    let prepared = app.dispatch(prep(), &token).await.unwrap();
    assert_eq!(prepared["model_called"], false);
    assert_eq!(app.dispatch(prep(), &token).await.unwrap(), prepared);
    assert_eq!(queued().await.unwrap(), 0);
    let operation = prepared["operation"].as_str().unwrap();
    let get_op = || {
        command(
            Action::Execute,
            Some("operation_status"),
            json!({"operation":operation}),
        )
    };
    assert_eq!(
        app.dispatch(get_op(), &token).await.unwrap()["status"],
        "awaiting_personal_confirmation"
    );
    let detail = format!("{base}/agents/mcp/operations/{operation}");
    assert_eq!(
        http.get(&detail)
            .header("cookie", "session=alice")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["attachments"],
        1
    );
    let start = || {
        http.post(format!("{detail}/start"))
            .header("cookie", "session=alice")
            .header("origin", origin)
            .header("x-company-action", "1")
            .json(&json!({"confirm":true}))
    };
    assert_eq!(
        start()
            .header("authorization", format!("Bearer {token}"))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        http.post(format!("{detail}/start"))
            .header("cookie", "session=alice")
            .json(&json!({"confirm":true}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(queued().await.unwrap(), 0);
    assert_eq!(start().send().await.unwrap().status(), 503);
    assert_eq!(queued().await.unwrap(), 0);
    let native_hash = sha2::Sha256::digest(format!(
        "{}:native_worker:mcp_analysis:{digest}",
        app.schema
    ));
    let mut native_lease = app.db.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(i64::from_be_bytes(native_hash[..8].try_into().unwrap()))
        .execute(&mut *native_lease)
        .await
        .unwrap();
    assert!(app.analysis_ready(&mut native_lease).await.unwrap());
    let (a, b) = tokio::join!(start().send(), start().send());
    let job = a.unwrap().json::<Value>().await.unwrap();
    assert_eq!(job["status"], "submitted");
    assert_eq!(job, b.unwrap().json::<Value>().await.unwrap());
    assert_eq!(queued().await.unwrap(), 1);
    let status = app.dispatch(get_op(), &token).await.unwrap();
    assert_eq!(status["job"]["id"], job["job"]);
    assert_eq!(status["job"]["status"], "queued");
    sqlx::query("UPDATE mcp_workspaces SET expires=0 WHERE owner='alice' AND id=$1")
        .bind(created["workspace"].as_str())
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(app.dispatch(get_op(), &token).await.unwrap(), status);
    let payload: String = sqlx::query_scalar(
        "SELECT payload FROM web_jobs WHERE owner='alice' AND subject='subject' AND id=$1",
    )
    .bind(job["job"].as_str().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["handles"], json!([handle]));
    assert_eq!(payload["eip_binding_revision"], "generation-1");
    assert_eq!(
        http.post(format!("{base}/agents/mcp/access"))
            .header("cookie", "session=alice")
            .header("origin", origin)
            .header("x-company-action", "1")
            .json(&json!({"client_id":"client","enabled":false}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert!(matches!(
        app.dispatch(command(Action::Execute, Some("artifact_get"), args), &token)
            .await,
        Err(Error::Denied("grant_revoked", _))
    ));
    idp.active.store(false, Ordering::Relaxed);
    assert!(matches!(
        app.identity(&token).await,
        Err(Error::Authentication)
    ));
}
use sha2::{Digest, Sha256};
use uuid::Uuid;
