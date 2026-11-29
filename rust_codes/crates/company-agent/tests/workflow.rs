use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};
use company_agent::{Agent, ClientModel, Config, Permissions, Role};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex},
};
use tokio::net::TcpListener;

type Traffic = Arc<Mutex<(VecDeque<Value>, Vec<Value>)>>;

async fn handler(
    State(state): State<Traffic>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Json<Value> {
    assert_eq!(headers["authorization"], "Bearer caller-key");
    let mut state = state.lock().unwrap();
    state.1.push(request);
    Json(state.0.pop_front().unwrap())
}
async fn model(replies: Vec<Value>) -> (ClientModel, Traffic) {
    let traffic = Arc::new(Mutex::new((replies.into(), vec![])));
    let app = Router::new()
        .route("/v1/chat/completions", post(handler))
        .with_state(traffic.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (
        ClientModel::new(&url, "caller-key".into()).unwrap(),
        traffic,
    )
}
fn call(name: &str, args: Value, id: &str) -> Value {
    json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"type":"function","id":id,"function":{"name":name,"arguments":args.to_string()},"extra_content":{"google":{"thought_signature":"sig"}}}]}}]})
}
fn answer(text: &str) -> Value {
    json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":text}}]})
}

#[tokio::test]
async fn delegation_uses_fixed_role_model_reads_only_supplied_text_and_returns_receipt() {
    let (client, traffic) = model(vec![
        call("delegate_knowledge", json!({"task":"Read note.md"}), "d"),
        call(
            "read_file",
            json!({"root":"attachments","path":"note.md","limit":1}),
            "r",
        ),
        answer("新里程碑"),
        answer("已讀第一行"),
    ])
    .await;
    let config = serde_json::from_value(json!({"model_name":"primary","role_models":{"knowledge":{"model":"reader","reasoning_effort":"low","max_tokens":1024}},"max_steps":4})).unwrap();
    let mut permissions = Permissions {
        delegate: BTreeSet::from([Role::Knowledge]),
        ..Default::default()
    };
    permissions
        .attachments
        .insert("note.md", "新里程碑\n第 2 行".as_bytes().to_vec())
        .unwrap();
    let agent = Agent::new(config, client, permissions).unwrap();
    assert_eq!(
        agent
            .run(Role::Coordinator, "Read the attached note")
            .await
            .unwrap(),
        "已讀第一行"
    );
    let state = traffic.lock().unwrap();
    let requests = &state.1;
    assert_eq!(
        requests
            .iter()
            .map(|r| r["model"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["primary", "reader", "reader", "primary"]
    );
    assert_eq!(requests[1]["reasoning_effort"], "low");
    assert_eq!(requests[1]["max_tokens"], 1024);
    let messages = requests[2]["messages"].as_array().unwrap();
    let receipt: Value =
        serde_json::from_str(messages.last().unwrap()["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        receipt["blocks"][0],
        json!({"location":"line:1","text":"新里程碑"})
    );
    assert_eq!(receipt["next_start"], 1);
    assert_eq!(
        messages[2]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
        "sig"
    );
    let final_receipt = requests[3]["messages"][3]["content"].as_str().unwrap();
    assert!(final_receipt.contains("新里程碑") && !final_receipt.contains("sha256"));
}

#[tokio::test]
async fn unavailable_tool_is_rejected_and_model_step_budget_is_shared() {
    let (client, t) = model(vec![call(
        "read_file",
        json!({"root":"attachments","path":"secret"}),
        "r",
    )])
    .await;
    let agent = Agent::new(
        Config::for_model("m".into()),
        client,
        Permissions::default(),
    )
    .unwrap();
    assert!(agent
        .run(Role::Knowledge, "read")
        .await
        .unwrap_err()
        .to_string()
        .contains("unavailable tool"));
    assert!(t.lock().unwrap().1[0].get("tools").is_none());

    let (client, t) = model(vec![call(
        "delegate_reviewer",
        json!({"task":"review"}),
        "d",
    )])
    .await;
    let mut config = Config::for_model("m".into());
    config.max_steps = 1;
    let agent = Agent::new(
        config,
        client,
        Permissions {
            delegate: BTreeSet::from([Role::Reviewer]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(agent
        .run(Role::Coordinator, "review")
        .await
        .unwrap_err()
        .to_string()
        .contains("budget exhausted"));
    assert_eq!(t.lock().unwrap().1.len(), 1);
}
