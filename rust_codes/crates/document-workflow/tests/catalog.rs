#![cfg(feature = "catalog")]
use document_workflow::catalog::OutputCatalog;
use sqlx::{PgPool, Row};
use std::{
    env,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

#[tokio::test]
#[ignore = "runs against the isolated cluster and Python-generated receipts in tests/postgres-contract.sh"]
async fn resolves_python_receipts_and_locks_before_releasing_a_reservation() {
    let dsn = env::var("EIP_TEST_DSN").unwrap();
    let path = env::var("EIP_TEST_KEY").unwrap();
    let key = Path::new(&path);
    let temp = tempfile::tempdir().unwrap();
    let link = temp.path().join("link");
    symlink(key, &link).unwrap();
    assert!(
        OutputCatalog::connect(&dsn, "eip_contract", &link)
            .await
            .is_err()
    );
    let insecure = temp.path().join("group-readable");
    std::fs::copy(key, &insecure).unwrap();
    std::fs::set_permissions(&insecure, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert!(
        OutputCatalog::connect(&dsn, "eip_contract", &insecure)
            .await
            .is_err()
    );

    let catalog = OutputCatalog::connect(&dsn, "eip_contract", key)
        .await
        .unwrap();
    let files = catalog
        .files_for_jobs("alice", &["j".into()])
        .await
        .unwrap();
    assert_eq!(files["j"].len(), 2);
    let file = files["j"].iter().find(|v| v.id == "first").unwrap();
    assert_eq!(file.kind, "document_pdf");
    assert_eq!(file.url, "/api/v1/files/first/content?attachment=true");
    assert_eq!(file.name, "公文.pdf");
    assert!(
        files["j"]
            .iter()
            .any(|v| v.id == "deleted" && v.state == "deleted")
    );
    assert!(
        catalog
            .files_for_jobs("alice", &["forged".into()])
            .await
            .is_err()
    );
    assert!(
        catalog
            .files_for_jobs("eve", &["j".into()])
            .await
            .unwrap()
            .is_empty()
    );

    let listed = catalog
        .list_receipts("alice", Some("stored"), 20)
        .await
        .unwrap();
    assert!(listed.iter().any(|v| v["id"] == "first"));
    assert!(
        listed
            .iter()
            .all(|v| v["id"] != "other" && v["state"] == "stored")
    );
    assert!(catalog.inspect_receipt("bob", "first").await.is_err());
    let first = catalog.receipt("alice", "first").await.unwrap();
    let review = catalog
        .annotate(&first, "Operator", "investigating", "紙本核對中")
        .await
        .unwrap();
    let status = catalog.inspect_receipt("alice", "first").await.unwrap();
    assert_eq!(status["reviews"][0]["id"], review);
    assert_eq!(status["reviews"][0]["note"], "紙本核對中");
    assert_eq!(status["receipt"]["name"], "公文.pdf");
    assert!(
        catalog
            .annotate(&first, "Operator", "verified", "manual")
            .await
            .is_err()
    );
    let admin = temp.path().join("admin");
    std::fs::write(&admin, b"fixture-admin").unwrap();
    std::fs::set_permissions(&admin, std::fs::Permissions::from_mode(0o600)).unwrap();
    let action = webui_stub().await;
    let verify = document_workflow::receipts::WebUiVerifier::new(&action.0, &admin).unwrap();
    let verified = verify.verify(&first).await.unwrap();
    assert_eq!(
        serde_json::to_value(&verified).unwrap()["outcome"],
        "verified"
    );
    catalog.reconcile(&first, &verified).await.unwrap();
    assert_eq!(
        catalog.inspect_receipt("alice", "first").await.unwrap()["receipt"]["projection_pending"],
        true
    );
    let deleted = catalog.receipt("alice", "deleted").await.unwrap();
    let missing = verify.verify(&deleted).await.unwrap();
    assert_eq!(
        serde_json::to_value(&missing).unwrap()["outcome"],
        "not_found"
    );
    assert!(catalog.reconcile(&deleted, &missing).await.is_err());
    action.1.abort();

    let db = PgPool::connect(&dsn).await.unwrap();
    let mut txn = db.begin().await.unwrap();
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('eip_contract:shared-content:s:k',0))",
    )
    .execute(&mut *txn)
    .await
    .unwrap();
    assert!(
        catalog
            .confirm_not_started("s", "k", "Operator", "Signed evidence")
            .await
            .is_err()
    );
    txn.rollback().await.unwrap();
    assert_eq!(
        catalog
            .analysis_records(Some("unknown"), 10)
            .await
            .unwrap()
            .len(),
        1
    );
    catalog
        .confirm_not_started("s", "k", "Operator", "Signed evidence")
        .await
        .unwrap();
    assert!(
        catalog
            .confirm_not_started("s", "k", "Operator", "duplicate")
            .await
            .is_err()
    );
    assert_eq!(
        catalog
            .analysis_records(Some("failed"), 10)
            .await
            .unwrap()
            .len(),
        1
    );
    let row=sqlx::query("SELECT actor,reason,previous_payload_sha256 FROM eip_contract.document_analysis_resolutions").fetch_one(&db).await.unwrap();
    assert_eq!(row.get::<String, _>("actor"), "Operator");
    assert_eq!(row.get::<String, _>("reason"), "Signed evidence");
    assert_eq!(row.get::<String, _>("previous_payload_sha256").len(), 64);
}

async fn webui_stub() -> (String, tokio::task::JoinHandle<()>) {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::get,
    };
    use serde_json::json;
    use sha2::{Digest, Sha256};
    let app=Router::new()
        .route("/api/v1/auths/",get(|headers:HeaderMap|async move {
            assert_eq!(headers["authorization"],"Bearer fixture-admin");
            Json(json!({"id":"operator1","role":"admin"}))
        }))
        .route("/api/v1/files/first",get(||async {
            Json(json!({"id":"first","user_id":"alice","meta":{"name":"公文.pdf","file_hash":format!("{:x}",Sha256::digest(b"document-data")),"data":{
                "kind":"renamed_pdf","source_file_id":"s","generated_by":"official_document_processor_pipe"}}}))
        }))
        .route("/api/v1/files/first/content",get(||async {"document-data"}))
        .fallback(||async{StatusCode::NOT_FOUND.into_response()});
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("http://{}", socket.local_addr().unwrap());
    (
        addr,
        tokio::spawn(async move {
            axum::serve(socket, app).await.unwrap();
        }),
    )
}
