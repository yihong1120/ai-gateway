use super::*;
use axum::{
    body::Body,
    extract::Form,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use serde_json::json;
use std::{collections::HashMap, io::Write};

const EVENT: &str = "2026-11-28 13:00:00;8";
async fn login_page() -> Response {
    (
        [(header::SET_COOKIE, "PHPSESSID=fixture; Path=/")],
        r#"<form><input name="_token" value="A&amp;B"></form>"#,
    )
        .into_response()
}
async fn landing(headers: HeaderMap, Form(f): Form<HashMap<String, String>>) -> Response {
    if headers.get(header::USER_AGENT).is_none() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    assert!(headers["cookie"]
        .to_str()
        .unwrap()
        .contains("PHPSESSID=fixture"));
    assert_eq!(f["_token"], "A&B");
    assert_eq!(f["ustr"], "Xu123,role");
    "OK".into_response()
}
async fn route_rpc(req: axum::extract::Request) -> Response {
    use axum::extract::FromRequest;
    let headers = req.headers().clone();
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/form-data"))
    {
        assert!(headers["cookie"]
            .to_str()
            .unwrap()
            .contains("u_str=Xu123,role"));
        let body = axum::body::to_bytes(req.into_body(), 65536).await.unwrap();
        let text = std::str::from_utf8(&body).unwrap();
        for s in [
            "CM_Import",
            "name=\"importfile\"",
            "filename=\"calendar.csv\"",
            "0K%2B100 %252B",
            "Xu123,role",
        ] {
            assert!(text.contains(s), "{s}");
        }
        let mut row = vec![json!(""); 29];
        row[0] = json!("inspection");
        return format!("var data={};", json!([[0], row, vec![json!(""); 29]])).into_response();
    }
    rpc(
        headers,
        Form::<HashMap<String, String>>::from_request(req, &())
            .await
            .unwrap(),
    )
    .await
}
async fn rpc(headers: HeaderMap, Form(f): Form<HashMap<String, String>>) -> Response {
    assert!(headers["cookie"]
        .to_str()
        .unwrap()
        .contains("PHPSESSID=fixture"));
    let result = if f["__rpcname"] == "Office3Login" {
        assert_eq!(f["login_name"], "fixture-eip");
        assert_eq!(f["login_passwd"], "fixture-pass");
        json!([[1], [], ["", "Xu123,role"]])
    } else {
        assert_eq!(f["u_str"], "Xu123,role");
        assert!(headers["cookie"]
            .to_str()
            .unwrap()
            .contains("u_str=Xu123,role"));
        match (f["ap_name"].as_str(), f["__tag"].as_str()) {
            ("wf", "flow_list") => {
                let mut row = vec![json!(""); 20];
                row[0] = json!("99");
                row[3] = json!("主旨");
                row[7] = json!("2026-11-28 11:22:00");
                row[9] = json!("1");
                json!([[0], row])
            }
            ("wf", "flow_detail") => {
                assert_eq!(f["flow_id"], "99");
                let mut row = vec![json!(""); 18];
                row[13] = json!("Text1=Office\u{1}Text7=%u5DE5%u5340");
                row[17] = json!("1");
                json!([[0], row, ["", "", "test.pdf", "/fo1/v-item", "", "", ""]])
            }
            ("cm", "event_list") => {
                let mut row = vec![json!(""); 20];
                row[2] = json!(EVENT);
                row[6] = json!("%u6703%u8B70%uD83D%uDE00");
                row[7] = json!("new Date(2026, 10, 28, 0, 0, 0)");
                row[8] = json!("0");
                row[9] = json!("780");
                row[10] = json!("810");
                json!([[0], row])
            }
            ("cm", "viewdtl") => {
                assert_eq!(f["event_id"], EVENT);
                let mut row = vec![json!(""); 43];
                row[0] = json!(EVENT);
                row[8] = json!("%u6703%u8B70");
                row[14] = json!("read%20me");
                json!([[0], row, [0]])
            }
            _ => panic!("unexpected RPC"),
        }
    };
    format!("<script>var data = {result}; unrelated_js();</script>").into_response()
}
#[test]
fn untrusted_rpc_is_data_and_strict_detail_rejects_literal_controls() {
    assert_eq!(
        parse::rpc("var data=[[0],[\"a\u{1}b\"]];", 0, false).unwrap()[1][0],
        "a\u{1}b"
    );
    assert!(parse::rpc("var data=[[0],[\"a\u{1}b\"]];", 0, true).is_err());
    assert!(parse::rpc("var data=side_effect();", 0, false).is_err());
}
#[tokio::test]
#[ignore = "uses fresh cluster prepared by company-agent/tests/postgres-contract.sh"]
async fn postgres_netask_contract() {
    let dsn = env::var("COMPANY_AGENT_TEST_DSN").unwrap();
    let db = PgPoolOptions::new()
        .connect_with(
            PgConnectOptions::from_str(&dsn)
                .unwrap()
                .options([("search_path", "eip_test")]),
        )
        .await
        .unwrap();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}", socket.local_addr().unwrap())).unwrap();
    let routes = Router::new()
        .route("/login", get(login_page))
        .route("/tw/findex.php", post(landing))
        .route("/rpc2.php", post(route_rpc))
        .route(
            "/fo1/d-item",
            get(|| async {
                Response::builder()
                    .status(StatusCode::OK)
                    .body(Body::from("%PDF-fixture"))
                    .unwrap()
            }),
        );
    tokio::spawn(async move { axum::serve(socket, routes).await.unwrap() });
    let key = Fernet::generate_key();
    let secret = Fernet::new(&key).unwrap().encrypt(
        json!({"owner":"fixture","value":{"account":"fixture-eip","password":"fixture-pass"}})
            .to_string()
            .as_bytes(),
    );
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(key.as_bytes()).unwrap();
    file.flush().unwrap();
    sqlx::query("INSERT INTO accounts(owner,identity,generation,enabled,next_run,secret) VALUES('fixture','123','gen',true,0,$1)").bind(secret.as_bytes()).execute(&db).await.unwrap();
    let manual =
        Session::manual_login_loopback(base.port().unwrap(), "fixture-eip", "fixture-pass")
            .await
            .unwrap();
    assert_eq!(manual.identity(), "123");
    let staged = manual.stage_calendar(b"0K+100 %2B").await.unwrap();
    assert_eq!(staged.len(), 1);
    assert_eq!(staged[0][0], "inspection");
    let store = AccountStore {
        db: db.clone(),
        key_file: file.path().into(),
        origin: base,
    };
    assert!(matches!(
        store.session("other", "gen").await,
        Err(Error::Binding)
    ));
    let s = store.session("fixture", "gen").await.unwrap();
    assert_eq!(s.identity(), "123");
    let docs = s
        .documents("inbox", Some("2026-11-01"), Some("2026-11-28"), 0)
        .await
        .unwrap();
    assert_eq!(docs[0]["subject"], "主旨");
    assert_eq!(docs[0]["unread"], true);
    let detail = s.document_detail("99", "inbox").await.unwrap();
    assert_eq!(detail["fields"][0], json!({"label":"工區","value":"工區"}));
    assert!(matches!(
        s.document_attachment(
            "99",
            "inbox",
            "test.pdf",
            "https://external.invalid/fo1/v-item",
            100
        )
        .await,
        Err(Error::Binding)
    ));
    assert_eq!(
        s.document_attachment("99", "inbox", "test.pdf", "/fo1/v-item", 100)
            .await
            .unwrap(),
        b"%PDF-fixture"
    );
    let events = s.calendar("2026-11-28", "2026-11-29").await.unwrap();
    assert_eq!(
        events[0],
        json!({"id":EVENT,"date":"2026-11-28","weekday":"星期六","subject":"會議😀","all_day":false,"start_time":"13:00","end_time":"13:30"})
    );
    assert_eq!(
        s.calendar_detail(EVENT).await.unwrap()["description"],
        "read me"
    );
    sqlx::query("UPDATE accounts SET generation='new' WHERE owner='fixture'")
        .execute(&db)
        .await
        .unwrap();
    assert!(matches!(
        s.calendar("2026-11-28", "2026-11-29").await,
        Err(Error::Binding)
    ));
}

#[test]
fn upload_credential_validates_bare_and_bearer_forms() {
    assert_eq!(
        login_wire::response_upload_token("Bearer one.two-three_4"),
        Some("one.two-three_4")
    );
    assert_eq!(
        login_wire::response_upload_token("  opaque+/==\t"),
        Some("opaque+/==")
    );
    for invalid in [
        "Bearer ",
        "basic unexpected",
        "Bearer token,other",
        "a=b",
        "invalid\nvalue",
        "寶",
    ] {
        assert!(login_wire::response_upload_token(invalid).is_none());
    }
    assert!(login_wire::response_upload_token(&"A".repeat(16_385)).is_none());
}

#[tokio::test]
async fn upload_credentials_rotate_without_leaving_the_session_or_replaying_uploads() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let uploads = Arc::new(AtomicUsize::new(0));
    let count = uploads.clone();
    let routes=Router::new()
        .route("/login",get(login_page)).route("/tw/findex.php",post(landing))
        .route("/rpc2.php",post(|h:HeaderMap,Form(f):Form<HashMap<String,String>>| async move {
            assert!(h.get(header::AUTHORIZATION).is_none());
            match f["__rpcname"].as_str() {
                "Office3Login"=> ([(header::AUTHORIZATION,"Bearer login-only")],r#"var data=[[1],[],["","Xu123,role"]];"#).into_response(),
                "PerManDepList"=>([(header::AUTHORIZATION,"rotated-by-rpc")],r#"var data=[[0],["","","","","71"]];"#).into_response(),
                "Detail"=> {
                    let mut fields=vec![json!("");43];
                    fields[0]=json!(EVENT);
                    format!("var data={};",json!([[0],fields,[1],["123","8","test.pdf","/fo1/v-fixture","","",""]])).into_response()
                }
                _=>panic!("unexpected fixture RPC"),
            }
        }))
        .route("/unauthorised",get(||async { (StatusCode::UNAUTHORIZED,[(header::AUTHORIZATION,"Bearer invalid-auth-reply")],"") }))
        .route("/fo1/d-fixture",get(|h:HeaderMap|async move {
            assert!(h.get(header::AUTHORIZATION).is_none());
            "%PDF-fixture"
        }))
        .route("/tw/fm/att_upload.php",post(move |h:HeaderMap|{let count=count.clone();async move {
            let call=count.fetch_add(1,Ordering::SeqCst);
            let want=match call {0=>"Bearer rotated-by-rpc",1=>"Bearer next-upload",2=>"Bearer login-only",_=>panic!("unexpected repeated upload")};
            assert_eq!(h[header::AUTHORIZATION],want);
            ([(header::AUTHORIZATION,"Bearer next-upload")],axum::Json(json!({"status":true,"data":{"id":8,"filename":"test.pdf","size":12,"url":"/fo1/v-fixture"}})))
        }}));
    let server = tokio::spawn(async move { axum::serve(socket, routes).await.unwrap() });
    let session = Session::manual_login_loopback(port, "fixture-eip", "fixture-pass")
        .await
        .unwrap();
    let separate = Session::manual_login_loopback(port, "fixture-eip", "fixture-pass")
        .await
        .unwrap();
    // No landing HTML token is provided. An ordinary RPC and an upload both rotate it.
    assert_eq!(session.attachment_site().await.unwrap(), "71");
    assert!(session.get("/unauthorised", 64).await.is_err());
    session
        .upload_calendar_pdf("test.pdf", b"%PDF-fixture")
        .await
        .unwrap();
    session
        .upload_calendar_pdf("test.pdf", b"%PDF-fixture")
        .await
        .unwrap();
    separate
        .upload_calendar_pdf("test.pdf", b"%PDF-fixture")
        .await
        .unwrap();
    assert_eq!(uploads.load(Ordering::SeqCst), 3);
    assert_eq!(
        session
            .read_calendar_pdf(EVENT, "test.pdf", "/fo1/v-fixture", 12)
            .await
            .unwrap(),
        b"%PDF-fixture"
    );
    assert!(session
        .read_calendar_pdf(EVENT, "test.pdf", "/fo1/v-fixture", 13)
        .await
        .is_err());
    server.abort();
}
