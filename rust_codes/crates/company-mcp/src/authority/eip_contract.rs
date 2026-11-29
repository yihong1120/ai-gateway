use super::*;
use axum::{extract::Form, routing::get};
use fernet::Fernet;
use std::{
    collections::HashMap,
    io::Write,
    sync::atomic::{AtomicUsize, Ordering},
};

async fn rpc(
    State(reads): State<Arc<AtomicUsize>>,
    Form(f): Form<HashMap<String, String>>,
) -> String {
    let data = if f["__rpcname"] == "Office3Login" {
        json!([[1], [], ["", "u125,"]])
    } else {
        reads.fetch_add(1, Ordering::Relaxed);
        match f["__tag"].as_str() {
            "flow_list" => {
                let mut v = vec![json!(""); 20];
                v[0] = json!("91");
                v[3] = json!("公司文件");
                v[7] = json!("2026-11-01");
                json!([[0], v])
            }
            "flow_detail" => {
                let mut v = vec![json!(""); 18];
                v[13] = json!("TextArea1=hello");
                v[17] = json!(1);
                json!([[0], v, ["", "", "a.pdf", "/fo/owned.pdf", "", "", ""]])
            }
            "event_list" => {
                let mut rows = vec![json!([0])];
                for i in 1..=64 {
                    let mut v = vec![json!(""); 20];
                    v[2] = json!(format!("2026-11-01 00:00:00;{i}"));
                    v[6] = json!("日".repeat(500));
                    v[7] = json!("new Date(2026, 10, 1, 0, 0, 0)");
                    v[8] = json!("1");
                    rows.push(json!(v))
                }
                json!(rows)
            }
            "viewdtl" => {
                let mut v = vec![json!(""); 43];
                v[0] = json!(f["event_id"]);
                v[8] = json!("meeting");
                v[14] = json!("status");
                json!([[0], v, [1], ["", "", "m.pdf", "/fo/m.pdf", "", "", ""]])
            }
            _ => panic!("unexpected {}", f["__tag"]),
        }
    };
    format!("var data = {data};")
}
pub(super) async fn fixture(
    eip: &PgPool,
) -> (
    tempfile::NamedTempFile,
    company_netask::AccountStore,
    Arc<AtomicUsize>,
) {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let reads = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/login",
            get(|| async { r#"<input name="_token" value="ok">"# }),
        )
        .route("/tw/findex.php", post(|| async { "OK" }))
        .route("/rpc2.php", post(rpc))
        .route(
            "/fo/owned.pdf",
            get(|| async {
                include_bytes!("../../../document-workflow/tests/fixtures/native.pdf").as_slice()
            }),
        )
        .with_state(reads.clone());
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let key = Fernet::generate_key();
    let cipher = Fernet::new(&key).unwrap();
    let secret = cipher.encrypt(
        json!({"owner":"alice","value":{"account":"fixture-eip","password":"fixture-pw"}})
            .to_string()
            .as_bytes(),
    );
    sqlx::query("UPDATE accounts SET identity='125',secret=$1 WHERE owner='alice'")
        .bind(secret.as_bytes())
        .execute(eip)
        .await
        .unwrap();
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(key.as_bytes()).unwrap();
    file.flush().unwrap();
    let store =
        company_netask::AccountStore::for_loopback_test(eip.clone(), file.path().into(), port);
    (file, store, reads)
}
pub(super) async fn check(s: &Authority, token: &str, ws: &Value, reads: &AtomicUsize) {
    let run = |name: &str, mut a: Value| {
        a["workspace"] = ws.clone();
        s.dispatch(
            Command {
                protocol: 1,
                action: Action::Execute,
                tool: Some(name.into()),
                arguments: a.as_object().unwrap().clone(),
                output: None,
            },
            token,
        )
    };
    let args = json!({"folder":"inbox","start":"2026-11-01","end":"2026-11-02"});
    let a = run("eip_query", args.clone()).await.unwrap();
    let h = &a["documents"][0]["handle"];
    assert_eq!(a["documents"][0]["subject"], "公司文件");
    assert_eq!(a, run("eip_query", args).await.unwrap());
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    let detail = run("eip_document_read", json!({"handle":h})).await.unwrap();
    assert_eq!(detail["fields"][0]["value"], "hello");
    assert!(detail["attachments"][0]["url"]
        .as_str()
        .unwrap()
        .starts_with("/agents/eip/"));
    let attachments = run("eip_attachments", json!({"handle":h})).await.unwrap();
    assert_eq!(attachments["attachments"][0]["name"], "a.pdf");
    let read = run(
        "eip_read_attachment",
        json!({"handle":attachments["attachments"][0]["handle"],"start":0,"limit":1}),
    )
    .await
    .unwrap();
    assert!(read["blocks"][0]["text"]
        .as_str()
        .is_some_and(|v| !v.is_empty()));
    assert_eq!(read["blocks"][0]["location"], "page:1/offset:0");
    let calls = reads.load(Ordering::Relaxed);
    let replay = run(
        "eip_read_attachment",
        json!({"handle":attachments["attachments"][0]["handle"],"start":0,"limit":1}),
    )
    .await
    .unwrap();
    assert_eq!(read, replay);
    assert_eq!(reads.load(Ordering::Relaxed), calls);
    let dates = json!({"start":"2026-11-01","end":"2026-11-02"});
    let first = run("eip_calendar_query", dates.clone()).await.unwrap();
    assert_eq!(first["total_count"], 64);
    assert!(first["next_page_handle"].is_string());
    let mut page = dates;
    page["page_handle"] = first["next_page_handle"].clone();
    let before = reads.load(Ordering::Relaxed);
    let second = run("eip_calendar_query", page).await.unwrap();
    assert!(second["count"].as_u64().unwrap() > 0);
    assert_eq!(reads.load(Ordering::Relaxed), before);
    let detail = run(
        "eip_calendar_detail",
        json!({"handle":first["events"][0]["handle"]}),
    )
    .await
    .unwrap();
    assert_eq!(detail["event"]["description"], "status");
    assert!(detail["attachments"][0]["handle"].is_string());
}
