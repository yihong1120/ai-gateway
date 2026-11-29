use super::*;
use axum::{http::HeaderMap, routing::post};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::net::TcpListener;

#[derive(Default)]
struct Access {
    calls: Mutex<Vec<String>>,
    revoke: AtomicBool,
}
const WORKLOAD: &str = "forty-three-characters-minimum-test-service-credential";
const PERSON: &str = "test-user-assertion";
const ORIGIN: &str = "https://company.example";
const ISSUER: &str = "https://identity.example/realm";

async fn authority(
    State(access): State<Arc<Access>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    assert_eq!(headers["authorization"], format!("Bearer {WORKLOAD}"));
    assert!(headers.get("cookie").is_none());
    let action = body["action"].as_str().unwrap();
    assert_eq!(body["protocol"], 1);
    if action != "health" {
        assert_eq!(headers["x-company-mcp-assertion"], PERSON);
    }
    let mut calls = access.calls.lock().unwrap();
    calls.push(action.to_owned());
    let value = match action {
        "authorize" => {
            json!({"client":"desktop","issuer":ISSUER,"resource":format!("{ORIGIN}{PATH}"),"owner":"bob","subject":"uuid","expires":SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()/60*60+180})
        }
        "grant"
            if access.revoke.load(Ordering::Relaxed) && calls.iter().any(|s| s == "execute") =>
        {
            return (
                StatusCode::CONFLICT,
                Json(json!({"code":"grant_revoked","message":"revoked"})),
            )
                .into_response()
        }
        "grant" => json!({"authorized":true}),
        "execute" => json!({"owner_data":"private-result-do-not-release-if-revoked"}),
        "validate" => {
            assert_eq!(
                body["output"]["owner_data"],
                "private-result-do-not-release-if-revoked"
            );
            json!({"valid":true})
        }
        "audit" => json!({"recorded":true}),
        "health" => {
            json!({"protocol":1,"resource":format!("{ORIGIN}{PATH}"),"issuer":ISSUER,"clients":["desktop"],"tools":service::Catalog::load().unwrap().digest})
        }
        _ => panic!("unexpected action"),
    };
    Json(value).into_response()
}

async fn servers() -> (String, Arc<Access>, reqwest::Client) {
    let access = Arc::new(Access::default());
    let private = Router::new()
        .route("/internal/company-mcp", post(authority))
        .with_state(access.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = Backend::new(
        format!(
            "http://{}/internal/company-mcp",
            listener.local_addr().unwrap()
        )
        .parse()
        .unwrap(),
        WORKLOAD.into(),
    )
    .unwrap();
    tokio::spawn(async move { axum::serve(listener, private).await.unwrap() });
    let settings = Settings {
        origin: ORIGIN.into(),
        issuer: ISSUER.into(),
        resource: format!("{ORIGIN}{PATH}"),
        hosts: vec!["company.example".into()],
        clients: vec!["desktop".into()],
        networks: vec!["127.0.0.0/8".parse().unwrap()],
        port: 18090,
    };
    let edge = Arc::new(Edge {
        settings,
        backend,
        catalog: service::Catalog::load().unwrap(),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(
            listener,
            app(edge).into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    (
        url,
        access,
        reqwest::Client::builder().no_proxy().build().unwrap(),
    )
}
fn rpc(
    client: &reqwest::Client,
    base: &str,
    method: &str,
    params: Value,
) -> reqwest::RequestBuilder {
    client
        .post(format!("{base}{PATH}"))
        .header("host", "company.example")
        .header("accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
}

#[tokio::test]
async fn sdk_uses_existing_authority_and_withholds_revoked_result() {
    let (base, access, http) = servers().await;
    let status = http.get(format!("{base}/readyz")).send().await.unwrap();
    assert!(status.status().is_success());
    let list = rpc(&http, &base, "tools/list", json!({}))
        .bearer_auth(PERSON)
        .send()
        .await
        .unwrap();
    let list: Value = list.json().await.unwrap();
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 16);
    let run = || {
        rpc(
            &http,
            &base,
            "tools/call",
            json!({"name":"connections_list","arguments":{}}),
        )
        .bearer_auth(PERSON)
    };
    access.calls.lock().unwrap().clear();
    let data: Value = run().send().await.unwrap().json().await.unwrap();
    assert_eq!(
        data["result"]["structuredContent"]["owner_data"],
        "private-result-do-not-release-if-revoked",
        "{data}"
    );
    assert_eq!(
        *access.calls.lock().unwrap(),
        [
            "authorize",
            "authorize",
            "grant",
            "execute",
            "authorize",
            "grant",
            "validate",
            "audit"
        ]
    );
    access.calls.lock().unwrap().clear();
    access.revoke.store(true, Ordering::Relaxed);
    let data: Value = run().send().await.unwrap().json().await.unwrap();
    assert_eq!(data["result"]["structuredContent"]["code"], "grant_revoked");
    assert!(!data.to_string().contains("private-result"));
}

#[tokio::test]
async fn boundary_and_validation_suppress_untrusted_values() {
    let (base, access, http) = servers().await;
    let denied = rpc(&http, &base, "tools/list", json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    assert!(denied.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .contains(META));
    let meta = http
        .get(format!("{base}{META}"))
        .header("host", "company.example")
        .send()
        .await
        .unwrap();
    assert_eq!(meta.headers()["cache-control"], "no-store");
    let meta: Value = meta.json().await.unwrap();

    assert_eq!(meta["resource"], format!("{ORIGIN}{PATH}"));
    for (client, expected) in [
        ("127.0.0.1", 200),
        ("192.0.2.4", 403),
        ("127.0.0.1, 192.0.2.4", 403),
    ] {
        let reply = http
            .get(format!("{base}{META}"))
            .header("host", "company.example")
            .header("x-forwarded-for", client)
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status().as_u16(), expected);
    }
    for (url, origin, expected) in [
        (format!("{PATH}?token=x"), ORIGIN, 400),
        (PATH.into(), "https://rejected.example", 403),
    ] {
        let res = http
            .get(format!("{base}{url}"))
            .header("host", "company.example")
            .header("origin", origin)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), expected);
    }
    assert!(access.calls.lock().unwrap().is_empty());
    for args in [
        json!({"secret":"do-not-echo-test"}),
        json!(["do-not-echo-test"]),
        json!("do-not-echo-test"),
    ] {
        let res = rpc(
            &http,
            &base,
            "tools/call",
            json!({"name":"connections_list","arguments":args}),
        )
        .bearer_auth(PERSON)
        .send()
        .await
        .unwrap();
        assert!(!res.text().await.unwrap().contains("do-not-echo-test"));
    }
    assert!(!access.calls.lock().unwrap().iter().any(|a| a == "execute"));
}
