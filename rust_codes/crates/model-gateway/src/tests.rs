use std::{
    net::{IpAddr, SocketAddr},
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, Method, Uri},
    response::IntoResponse,
    routing::{get, post},
};
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};
use sqlx::{Executor, PgPool, postgres::PgConnectOptions};
use tokio::sync::{Mutex, Notify, mpsc};
use tokio_stream::wrappers::ReceiverStream;

use crate::{Service, config::Config, gateway, storage};
use axum::Json;

async fn serve(router: Router) -> Url {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    Url::parse(&format!("http://{addr}")).unwrap()
}
fn config(url: Url) -> Config {
    Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        dsn: PgConnectOptions::new(),
        schema: "company_ai_access_test".into(),
        upstream: url.clone(),
        master_key: "test-master".into(),
        environment: "test".into(),
        admin_roles: vec!["administrator".into()],
        audience: None,
        control_origins: vec![],
        approval_path: "/company-ai/setup".into(),
        models: vec!["gemini-test".into()],
        codex: Some(("1.0.0".into(), json!({"models":[{"slug":"gemini-test"}]}))),
        mcp: Value::Null,
        origin: "https://example.test".into(),
        allow: vec!["127.0.0.1/32".parse().unwrap()],
        deny: vec![],
        bridge: Some("private-bridge".into()),
        proxy: Some("private-network-proof".into()),
        issuer: url.join("/realms/test").unwrap(),
        directory_client: "reader".into(),
        directory_secret: "directory-secret".into(),
        role_client: "role-client".into(),
        roles: vec!["staff".into()],
    }
}
fn client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

#[test]
fn network_gate_rejects_unsigned_forwarded_identity_and_denied_subnets() {
    let addr: IpAddr = "127.0.0.1".parse().unwrap();
    let mut cfg = config(Url::parse("http://127.0.0.1").unwrap());
    let mut h = HeaderMap::new();
    assert_eq!(gateway::source_ip(addr, &h, &cfg).unwrap(), addr);
    h.insert("x-forwarded-for", "192.0.2.1".parse().unwrap());
    assert_eq!(gateway::source_ip(addr, &h, &cfg).unwrap_err().status, 403);
    h.insert("x-company-ai-network-proxy", "wrong".parse().unwrap());
    h.insert("x-company-ai-client-ip", "127.0.0.1".parse().unwrap());
    assert_eq!(gateway::source_ip(addr, &h, &cfg).unwrap_err().status, 403);
    h.insert(
        "x-company-ai-network-proxy",
        "private-network-proof".parse().unwrap(),
    );
    assert_eq!(gateway::source_ip(addr, &h, &cfg).unwrap(), addr);
    cfg.deny.push("127.0.0.1/32".parse().unwrap());
    assert_eq!(gateway::source_ip(addr, &h, &cfg).unwrap_err().status, 403);
}
#[test]
fn only_messages_endpoints_allow_exact_sdk_query() {
    for (uri, ok) in [
        ("/company-ai/v1/messages?beta=true", true),
        ("/company-ai/v1/messages/count_tokens?beta=true", true),
        ("/company-ai/v1/messages?beta=true&key=x", false),
        ("/company-ai/v1/chat/completions?beta=true", false),
    ] {
        assert_eq!(
            gateway::query_ok(&Uri::from_str(uri).unwrap(), &Method::POST).is_ok(),
            ok
        );
    }
}
#[tokio::test]
async fn sse_streams_first_event_before_upstream_finishes() {
    let finish = Arc::new(Notify::new());
    let signal = finish.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || async move {
            let (sender, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(1);
            tokio::spawn(async move {
                sender
                    .send(Ok(Bytes::from_static(b"data: first\n\n")))
                    .await
                    .unwrap();
                signal.notified().await;
                let _ = sender
                    .send(Ok(Bytes::from_static(b"data: [DONE]\n\n")))
                    .await;
            });
            (
                [
                    ("content-type", "text/event-stream"),
                    ("set-cookie", "private=1"),
                ],
                Body::from_stream(ReceiverStream::new(rx)),
            )
        }),
    );
    let url = serve(app).await;
    let app = Router::new().route(
        "/chat",
        post(move || async move {
            gateway::forward(
                &client(),
                &url,
                "/v1/chat/completions",
                &HeaderMap::new(),
                "device-key",
                "subject",
                json!({"model":"gemini-test","messages":[]}),
            )
            .await
        }),
    );
    let mut response = client()
        .post(serve(app).await.join("chat").unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(!response.headers().contains_key("set-cookie"));
    let first = tokio::time::timeout(Duration::from_secs(2), response.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.as_ref(), b"data: first\n\n");
    finish.notify_one();
    assert_eq!(
        response.bytes().await.unwrap().as_ref(),
        b"data: [DONE]\n\n"
    );
}

#[tokio::test]
async fn masks_upstream_errors_and_never_returns_redirects() {
    let app = Router::new()
        .route(
            "/v1/messages",
            post(|| async {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({"error":{"type":"budget_exceeded","message":"upstream-secret"}})),
                )
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|| async {
                (
                    StatusCode::TEMPORARY_REDIRECT,
                    [("location", "http://127.0.0.1:1/private")],
                    "secret",
                )
            }),
        );
    let url = serve(app).await;
    for (path, status, code) in [
        ("/v1/messages", 429, "ai_access_budget_exceeded"),
        ("/v1/chat/completions", 502, "ai_access_upstream_rejected"),
    ] {
        let error = gateway::forward(
            &client(),
            &url,
            path,
            &HeaderMap::new(),
            "device-key",
            "subject",
            json!({"model":"model"}),
        )
        .await
        .unwrap_err();
        assert_eq!((error.status, error.code), (status, code));
    }
}

#[tokio::test]
#[ignore = "tests/postgres-contract.sh creates an isolated PostgreSQL cluster"]
async fn postgres_http_contract() {
    let url = std::env::var("MODEL_GATEWAY_TEST_DSN").unwrap();
    let conn = PgPool::connect(&url).await.unwrap();
    conn.execute("CREATE SCHEMA company_ai_access_test; CREATE TABLE company_ai_access_test.schema_version(version int primary key);
        INSERT INTO company_ai_access_test.schema_version VALUES(1);
        CREATE TABLE company_ai_access_test.records(kind text not null, id text not null, subject text not null, data jsonb not null, primary key(kind,id));
        CREATE TABLE company_ai_access_test.audit(at bigint,event text,subject text,device text); CREATE TABLE company_ai_access_test.limits(id text primary key,count int,until bigint)").await.unwrap();

    let captures = Arc::new(Mutex::new(Vec::<(HeaderMap, Value)>::new()));
    let capture = captures.clone();
    let token_calls = Arc::new(AtomicUsize::new(0));
    let visits = token_calls.clone();
    let keys = Arc::new(Mutex::new(std::collections::HashMap::<String, Value>::new()));
    let key_info = keys.clone();
    let create_key = keys.clone();
    let backend=Router::new()
        .route("/realms/test/protocol/openid-connect/token",post(move||{
            visits.fetch_add(1,Ordering::Relaxed);
            async {Json(json!({"access_token":"reader-token","expires_in":600}))}
        }))
        .route("/admin/realms/test/users/{sub}",get(|axum::extract::Path(sub): axum::extract::Path<String>,h: HeaderMap| async move{
            assert_eq!(h["authorization"],"Bearer reader-token");
            Json(json!({"id":sub,"enabled":sub!="disabled"}))
        }))
        .route("/admin/realms/test/users/{sub}/role-mappings/clients/role-client/composite",get(||async {Json(json!([{"name":"staff"}]))}))
        .route("/key/info",get(move|axum::extract::Query(query):axum::extract::Query<std::collections::HashMap<String,String>>,h:HeaderMap|{
            let key_info=key_info.clone();
            async move{
                assert_eq!(h["authorization"],"Bearer test-master");
                if query["key"]==storage::digest("staff-key") {
                    return Json(json!({"info":{"key_alias":"company-ai-test-device","metadata":{"company_ai_device":"device","company_ai_subject":"member","company_ai_environment":"test"},"models":["gemini-test"],"allowed_routes":["/v1/messages","/v1/messages/count_tokens","/v1/models","/v1/chat/completions"]}})).into_response();
                }
                let map=key_info.lock().await;
                match map.get(&query["key"]) {Some(v)=>Json(json!({"info":v})).into_response(),None=>StatusCode::NOT_FOUND.into_response()}
            }
        }))
        .route("/key/generate",post(move|h:HeaderMap,Json(v):Json<Value>|{
            let create_key=create_key.clone();
            async move{
                assert_eq!(h["authorization"],"Bearer test-master");
                let key=v["key"].as_str().unwrap();
                create_key.lock().await.insert(storage::digest(key),v);
                StatusCode::SERVICE_UNAVAILABLE // Simulate a committed create with a lost acknowledgement.
            }
        }))
        .route("/key/update",post(|h:HeaderMap,Json(v):Json<Value>|async move{
            assert_eq!(h["authorization"],"Bearer test-master");
            assert_eq!(v["blocked"],true);
            Json(json!({}))
        }))
        .route("/v1/chat/completions",post(move|h:HeaderMap,Json(v):Json<Value>|{
            let capture=capture.clone();
            async move{capture.lock().await.push((h,v)); Json(json!({"choices":[{"message":{"content":"ok"}}]})).into_response()}
        }));
    let backend = serve(backend).await;
    let cfg = config(backend);
    let connopt = PgConnectOptions::from_str(&url).unwrap();
    let registry = storage::Registry::connect(&connopt, &cfg.schema)
        .await
        .unwrap();
    assert!(
        storage::Registry::connect(&connopt, &cfg.schema)
            .await
            .is_err()
    );
    for (id, subject, key) in [
        ("device", "member", "staff-key"),
        ("two", "disabled", "disabled-key"),
    ] {
        let record = json!({"id":id,"subject":subject,"status":"active","expires_at":crate::now()+5000,"hard_expires_at":crate::now()+6000,"acked":true,"key_hash":storage::digest(key)});
        sqlx::query("INSERT INTO company_ai_access_test.records VALUES ('device',$1,$2,$3)")
            .bind(id)
            .bind(subject)
            .bind(record)
            .execute(&conn)
            .await
            .unwrap();
    }
    let app = serve(gateway::router(Arc::new(Service {
        config: cfg,
        db: registry,
        client: client(),
        directory: Default::default(),
        control: crate::control::Control::fixture(),
    })))
    .await;
    let models = app.join("/company-ai/v1/models").unwrap();
    let chat = app
        .join("/company-ai/v1/antigravity/v1/chat/completions")
        .unwrap();
    let c = client();
    assert_eq!(c.get(models.clone()).send().await.unwrap().status(), 401);
    assert_eq!(
        c.get(models.clone())
            .bearer_auth("unknown")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        c.get(models.clone())
            .bearer_auth("test-master")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        c.get(models.clone())
            .bearer_auth("disabled-key")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let disabled: String = sqlx::query_scalar(
        "SELECT data->>'status' FROM company_ai_access_test.records WHERE id='two'",
    )
    .fetch_one(&conn)
    .await
    .unwrap();
    assert_eq!(disabled, "revoked");
    assert_eq!(
        c.get(models.clone())
            .header("x-api-key", "staff-key")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["data"][0]["id"],
        "gemini-test"
    );
    let v = json!({"model":"gemini-test","messages":[{"role":"user","content":"hello"}],"api_base":"http://spoof/","api_key":"evil","extra_headers":{"authorization":"bogus"},"user":"false-sub","metadata":{"user_id":"wrong"}});
    let r = c
        .post(chat.clone())
        .bearer_auth("staff-key")
        .header("x-litellm-customer-id", "spoof")
        .header("x-goog-api-client", "tool/1")
        .header("cookie", "secret=1")
        .json(&v)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let seen = captures.lock().await;
    assert_eq!(seen.len(), 1);
    let (h, v) = &seen[0];
    assert_eq!(h["authorization"], "Bearer staff-key");
    assert_eq!(h["x-litellm-customer-id"], "member");
    assert!(!h.contains_key("cookie"));
    assert_eq!(v["user"], "member");
    assert_eq!(v["metadata"]["user_id"], "member");
    assert_eq!(v["litellm_metadata"]["user"], "member");
    assert_eq!(v["extra_headers"], json!({"x-goog-api-client":"tool/1"}));
    assert!(!v.as_object().unwrap().contains_key("api_base"));
    assert!(!v.as_object().unwrap().contains_key("api_key"));
    drop(seen);
    assert_eq!(
        c.post(chat.clone())
            .bearer_auth("staff-key")
            .json(&json!({"model":"other"}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        c.post(chat.clone())
            .bearer_auth("staff-key")
            .body("invalid")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        c.post(app.join("/company-ai/v1/responses").unwrap())
            .bearer_auth("staff-key")
            .json(&json!({"model":"gemini-test"}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(token_calls.load(Ordering::Relaxed), 1);
    sqlx::query("UPDATE company_ai_access_test.records SET data=jsonb_set(data,'{status}','\"revoked\"') WHERE id='device'").execute(&conn).await.unwrap();
    assert_eq!(
        c.post(chat)
            .bearer_auth("staff-key")
            .json(&json!({"model":"gemini-test"}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    device_lifecycle(&app, &c, &conn).await;
    sqlx::query("UPDATE company_ai_access_test.limits SET count=300")
        .execute(&conn)
        .await
        .unwrap();
    let limited = c.get(models).bearer_auth("staff-key").send().await.unwrap();
    assert_eq!(limited.status(), 429);
    assert_eq!(limited.headers()["retry-after"], "60");
}

async fn device_lifecycle(app: &Url, client: &Client, db: &PgPool) {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    let api = app.join("/api/company-ai/").unwrap();
    let url = |p: &str| api.join(p).unwrap();
    let trusted = |req: reqwest::RequestBuilder| {
        req.header("x-company-ai-bridge", "private-bridge")
            .header("x-company-ai-client-ip", "127.0.0.1")
            .header("x-company-ai-subject", "member")
    };
    let mutation = |req: reqwest::RequestBuilder| {
        trusted(req)
            .header("origin", "https://example.test")
            .header("x-company-ai-action", "1")
    };
    let verifier = "a".repeat(43);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let input = json!({"device_name":"Laptop","code_challenge":challenge});
    assert_eq!(
        client
            .post(url("device/start"))
            .header("origin", "https://example.test")
            .json(&input)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let start = client
        .post(url("device/start"))
        .json(&input)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let id = start["request_id"].as_str().unwrap();
    let proof = json!({"request_id":id,"code_verifier":verifier});
    let poll = || client.post(url("device/poll")).json(&proof);
    assert_eq!(
        poll().send().await.unwrap().json::<Value>().await.unwrap(),
        json!({"status":"pending"})
    );
    assert_eq!(
        client
            .post(url("device/poll"))
            .json(&json!({"request_id":id,"code_verifier":"x".repeat(44)}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let approve = url(&format!("enrollments/{id}/approve"));
    let payload = json!({"user_code":start["user_code"],"confirm":true});
    assert_eq!(
        trusted(client.post(approve.clone()))
            .json(&payload)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .get(url("devices"))
            .header("x-company-ai-subject", "member")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let approved = mutation(client.post(approve))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(approved["status"], "approved", "{approved}");
    let new_id = approved["device_id"].as_str().unwrap();
    assert_eq!(poll().send().await.unwrap().status(), 503);
    let delivered = poll().send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(delivered["status"], "ready", "{delivered}");
    assert_eq!(
        poll().send().await.unwrap().json::<Value>().await.unwrap()["key"],
        delivered["key"]
    );
    for _ in 0..2 {
        let ack = client
            .post(url("device/ack"))
            .json(&proof)
            .send()
            .await
            .unwrap();
        assert_eq!(ack.json::<Value>().await.unwrap()["status"], "completed");
    }
    assert_eq!(poll().send().await.unwrap().status(), 410);
    let listed = trusted(client.get(url("devices")))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!listed.contains("key_box") && !listed.contains(delivered["key"].as_str().unwrap()));
    let revoke = url(&format!("devices/{new_id}/revoke"));
    let revoked = mutation(client.post(revoke))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        revoked,
        json!({"status":"revoked","upstream_block_pending":false})
    );
    assert_eq!(
        client
            .get(app.join("/company-ai/v1/models").unwrap())
            .bearer_auth(delivered["key"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let activated: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM company_ai_access_test.audit WHERE event='activated' AND device=$1",
    )
    .bind(new_id)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(activated, 1);
}
