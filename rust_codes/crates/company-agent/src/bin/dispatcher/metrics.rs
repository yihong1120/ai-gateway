use super::native_chat::Engine;
use anyhow::{ensure, Result};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, RwLock,
    },
};

pub struct Metrics {
    public_host: String,
    company: usize,
    documents: usize,
    engine: Option<Arc<Engine>>,
    claimed_company: AtomicUsize,
    claimed_docs: AtomicUsize,
    compatibility: RwLock<Option<Value>>,
}
impl Metrics {
    pub async fn bind(
        company: usize,
        documents: usize,
        engine: Option<Arc<Engine>>,
    ) -> Result<Option<Arc<Self>>> {
        let Some(address) = std::env::var_os("RUST_AGENT_WORKER_METRICS_LISTEN") else {
            return Ok(None);
        };
        let address: SocketAddr = address.to_str().unwrap_or("").parse()?;
        ensure!(
            address.ip() == Ipv4Addr::LOCALHOST && address.port() > 0,
            "worker metrics requires a fixed 127.0.0.1 socket"
        );
        let listener = tokio::net::TcpListener::bind(address).await?;
        let metrics = Arc::new(Self {
            public_host: address.to_string(),
            company,
            documents,
            engine,
            claimed_company: AtomicUsize::new(0),
            claimed_docs: AtomicUsize::new(0),
            compatibility: RwLock::new(None),
        });
        let router = Router::new()
            .route("/capacity", get(snapshot))
            .with_state(metrics.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(Some(metrics))
    }
    pub fn counts(&self, company: usize, documents: usize) {
        self.claimed_company.store(company, Ordering::Relaxed);
        self.claimed_docs.store(documents, Ordering::Relaxed);
    }
    pub fn compatibility(&self, slots: Value) {
        if let Ok(mut state) = self.compatibility.write() {
            *state = Some(slots);
        }
    }
}
async fn snapshot(State(m): State<Arc<Metrics>>, h: HeaderMap) -> Response {
    if h.get("host").and_then(|v| v.to_str().ok()) != Some(&m.public_host)
        || ["origin", "cookie", "sec-fetch-site"]
            .iter()
            .any(|key| h.contains_key(*key))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut values = json!({"company_agent":{"active":m.claimed_company.load(Ordering::Relaxed),"limit":m.company},
        "documents":{"executing":m.claimed_docs.load(Ordering::Relaxed),"limit":m.documents}});
    if let Some(engine) = &m.engine {
        values["models"] = json!({"limit":engine.model_limit,"active":engine.model_active.load(Ordering::Relaxed)});
    }
    if let Some(child) = m.compatibility.read().ok().and_then(|v| v.clone()) {
        values["compatibility"] = child;
    }
    ([("cache-control", "no-store")], Json(values)).into_response()
}
