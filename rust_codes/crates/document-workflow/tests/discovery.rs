#![cfg(feature = "discovery")]
use axum::{
    Form, Json, Router,
    http::HeaderMap,
    routing::{get, post},
};
use chrono::Utc;
use company_netask::AccountStore;
use document_workflow::{catalog::OutputCatalog, receipts::WebUiVerifier};
use fernet::Fernet;
use serde_json::{Value, json};
use sqlx::{
    Row,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    collections::HashMap,
    io::Write,
    path::PathBuf,
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[tokio::test]
#[ignore = "requires disposable schema in postgres-contract.sh"]
async fn discovery_scans_verified_folders_and_preserves_durable_state() {
    let dsn = std::env::var("EIP_TEST_DSN").unwrap();
    let key = PathBuf::from(std::env::var("EIP_TEST_KEY").unwrap());
    let store = OutputCatalog::connect(&dsn, "eip_contract", &key)
        .await
        .unwrap();
    let mut detail = serde_json::json!([vec![""; 43], [0]]);
    detail[0][0] = serde_json::json!("fixture-event");
    let mut with_pdf = detail.clone();
    with_pdf[0][41] = serde_json::json!("verified.pdf");
    assert!(
        store
            .advance_managed("owner", detail.clone(), with_pdf.clone())
            .await
            .is_err()
    );
    store
        .begin_managed_creation("owner", "fixture-source")
        .await
        .unwrap();
    store
        .register_managed_creation(
            "owner",
            "fixture-event",
            "fixture-source",
            "test",
            detail.clone(),
            vec![],
        )
        .await
        .unwrap();
    let mut refreshed = detail.clone();
    refreshed[0][1] = serde_json::json!("new-edit-token");
    store
        .advance_managed("owner", refreshed, with_pdf.clone())
        .await
        .unwrap();
    assert!(
        store
            .advance_managed("owner", detail, with_pdf.clone())
            .await
            .is_err()
    );
    assert!(
        store
            .managed_for_keys("owner", vec!["fixture-source".into()])
            .await
            .is_err()
    );
    let db = PgPoolOptions::new()
        .connect_with(
            PgConnectOptions::from_str(&dsn)
                .unwrap()
                .options([("search_path", "eip_contract")]),
        )
        .await
        .unwrap();
    let owner = "discovery";
    let cipher = Fernet::new(&std::fs::read_to_string(&key).unwrap()).unwrap();
    let credential = cipher.encrypt(
        json!({"owner":owner,"value":{"account":"fixture-account","password":"fixture-pass"}})
            .to_string()
            .as_bytes(),
    );
    sqlx::query("INSERT INTO accounts(owner,identity,generation,enabled,secret,next_run,scan_start) VALUES ($1,'123','g',TRUE,$2,0,$3)").bind(owner).bind(credential.as_bytes()).bind(Utc::now().timestamp() as f64-86400.).execute(&db).await.unwrap();
    let mut token = tempfile::NamedTempFile::new().unwrap();
    token.write_all(b"verified-reader").unwrap();
    token.flush().unwrap();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let broken = Arc::new(AtomicBool::new(false));
    let broken_rpc = broken.clone();
    let router = Router::new()
        .route(
            "/api/v1/auths/",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers["authorization"], "Bearer verified-reader");
                Json(json!({"id":"discovery","role":"user"}))
            }),
        )
        .route(
            "/login",
            get(|| async {
                (
                    [(axum::http::header::SET_COOKIE, "sid=fixture; Path=/")],
                    "<form><input name='_token' value='nonce'></form>",
                )
            }),
        )
        .route("/tw/findex.php", post(|| async { "OK" }))
        .route(
            "/rpc2.php",
            post(move |Form(f): Form<HashMap<String, String>>| {
                let broken = broken_rpc.clone();
                async move {
                    let v = if f["__rpcname"] == "Office3Login" {
                        assert_eq!(f["login_name"], "fixture-account");
                        json!([[1], [], ["", "Xu123,role"]])
                    } else {
                        assert_eq!(f["__rpcname"], "List");
                        assert_eq!(f["u_str"], "Xu123,role");
                        let folder = &f["curfolder"];
                        assert_eq!(f["start_date"].is_empty(), folder == "inbox");
                        let mut data = vec![json!([0])];
                        let ids = if broken.load(Ordering::SeqCst) && folder == "notify" {
                            (100..120).collect::<Vec<_>>()
                        } else {
                            match folder.as_str() {
                                "inbox" => vec![1],
                                "sign" => vec![1, 2, 3],
                                "notify" | "sent" => vec![],
                                _ => panic!(),
                            }
                        };
                        for id in ids {
                            let mut row = vec![json!(""); 20];
                            row[0] = json!(id.to_string());
                            row[3] = json!("公文");
                            row[7] = if id == 2 {
                                json!(Utc::now().to_rfc3339())
                            } else {
                                json!("2020-01-01 11:11:11")
                            };
                            data.push(json!(row))
                        }
                        json!(data)
                    };
                    format!("var data={v};")
                }
            }),
        );
    tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let accounts = AccountStore::for_loopback_test(db.clone(), key, port);
    let webui = WebUiVerifier::new(&format!("http://127.0.0.1:{port}"), token.path()).unwrap();
    assert_eq!(
        store.discover(&accounts, &webui).await.unwrap(),
        json!({"created":2,"observed":2})
    );
    let rows = sqlx::query(
        "SELECT id,document_id,phase,payload FROM tasks WHERE owner=$1 ORDER BY document_id",
    )
    .bind(owner)
    .fetch_all(&db)
    .await
    .unwrap();
    let decode = |row: &sqlx::postgres::PgRow| -> Value {
        serde_json::from_slice(
            &cipher
                .decrypt(std::str::from_utf8(row.get::<&[u8], _>("payload")).unwrap())
                .unwrap(),
        )
        .unwrap()
    };
    assert_eq!(decode(&rows[0])["value"]["document"]["folder"], "inbox");
    assert_eq!(decode(&rows[1])["value"]["document"]["folder"], "sign");
    sqlx::query("UPDATE tasks SET phase='no_pdf',updated=0 WHERE owner=$1 AND document_id='1'")
        .bind(owner)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE tasks SET phase='needs_review' WHERE owner=$1 AND document_id='2'")
        .bind(owner)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        store.discover(&accounts, &webui).await.unwrap(),
        json!({"created":0,"observed":2})
    );
    let row = sqlx::query("SELECT phase,payload FROM tasks WHERE owner=$1 AND document_id='1'")
        .bind(owner)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(row.get::<&str, _>("phase"), "discovered");
    assert_eq!(decode(&row)["value"]["no_pdf_recheck_started"], true);
    sqlx::query("UPDATE tasks SET phase='no_pdf',updated=0 WHERE owner=$1 AND document_id='1'")
        .bind(owner)
        .execute(&db)
        .await
        .unwrap();
    store.discover(&accounts, &webui).await.unwrap();
    let phases: Vec<String> =
        sqlx::query_scalar("SELECT phase FROM tasks WHERE owner=$1 ORDER BY document_id")
            .bind(owner)
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(phases, ["no_pdf", "needs_review"]);
    broken.store(true, Ordering::SeqCst);
    assert!(store.discover(&accounts, &webui).await.is_err());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE owner=$1")
        .bind(owner)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 2);
    sqlx::query("UPDATE accounts SET enabled=FALSE WHERE owner=$1")
        .bind(owner)
        .execute(&db)
        .await
        .unwrap();
    assert!(store.discover(&accounts, &webui).await.is_err());
    assert!(
        store
            .remember_snapshot(owner, "123", "g", &[])
            .await
            .is_err()
    );
}
