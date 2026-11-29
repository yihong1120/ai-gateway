//! Host supervisor heartbeats and current-process manual workbench admission.
use super::*;
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone)]
pub(super) struct ManualActivity {
    limit: usize,
    counts: Arc<Mutex<(usize, usize)>>,
}
impl ManualActivity {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            counts: Default::default(),
        }
    }
    pub fn start(&self) -> Task {
        self.counts.lock().unwrap_or_else(|e| e.into_inner()).0 += 1;
        Task {
            counts: self.counts.clone(),
            active: false,
        }
    }
    fn snapshot(&self) -> Value {
        let (waiting, active) = *self.counts.lock().unwrap_or_else(|e| e.into_inner());
        json!({"limit":self.limit,"active":active,"waiting":waiting})
    }
}
pub(super) struct Task {
    counts: Arc<Mutex<(usize, usize)>>,
    active: bool,
}
impl Task {
    pub fn acquired(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        counts.0 -= 1;
        counts.1 += 1;
        self.active = true;
    }
}
impl Drop for Task {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if self.active {
            counts.1 -= 1;
        } else {
            counts.0 -= 1;
        }
    }
}
#[derive(Serialize, Deserialize)]
struct Worker {
    status: StateName,
    failures: u64,
    last_error_type: Option<String>,
    last_success: Option<f64>,
    retry_at: Option<f64>,
    successes: u64,
    standby_count: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StateName {
    Starting,
    Running,
    Standby,
    Backoff,
    Stopped,
}
#[derive(Serialize, Deserialize)]
struct Workers {
    scheduler: Worker,
    cleanup: Worker,
    outputs: Worker,
}
async fn read(app: &App, h: &HeaderMap, op: &str) -> Result<Value> {
    let admin = app.verified(h, true).await?;
    tokio::time::timeout(
        Duration::from_secs(5),
        app.bridge.value(&admin, op, json!({})),
    )
    .await
    .map_err(|_| Error::host())?
}
pub(super) async fn workers(State(app): State<App>, h: HeaderMap) -> Result<Response> {
    if app.bridge.0.is_none() {
        app.verified(&h, true).await?;
        let mut health = app.live.heartbeat().await;
        if let Some(scan) = &app.scan {
            health["workers"]["scheduler"] = json!(scan.snapshot());
        }
        if let Some(monitor) = &app.outputs {
            health["workers"]["outputs"] = monitor.snapshot();
        }
        return Ok(reply(200, health));
    }
    let mut workers: Workers =
        serde_json::from_value(read(&app, &h, "health").await?).map_err(|_| Error::host())?;
    for w in [
        &mut workers.scheduler,
        &mut workers.cleanup,
        &mut workers.outputs,
    ] {
        if w.last_error_type.as_ref().is_some_and(|e| {
            e.is_empty()
                || e.len() > 128
                || !e.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        }) {
            w.last_error_type = Some("RuntimeError".into());
        }
    }
    Ok(reply(200, json!({"workers":workers})))
}
fn metrics(source: &Value, group: &str, keys: &[&str]) -> Result<Value> {
    let mut out = json!({});
    for key in keys {
        out[key] = json!(source[group][key].as_u64().ok_or_else(Error::host)?);
    }
    Ok(out)
}
pub(super) async fn capacity(State(app): State<App>, h: HeaderMap) -> Result<Response> {
    if app.bridge.0.is_none() {
        app.verified(&h, true).await?;
        let manual = app.activity.snapshot();
        let (models, ocr) = document_workflow::group_analysis::activity();
        let limit = app.activity.limit;
        let automatic = app
            .scan
            .as_ref()
            .map_or(0, |scan| scan.snapshot().active_accounts);
        return Ok(reply(
            200,
            json!({
                "source":"standalone","native_manual":manual,
                "documents":{"limit":limit,"active":manual["active"],"resource_waiting":manual["waiting"]},
                "eip":{"limit":limit,"active":manual["active"],"waiting":manual["waiting"],"manual_tasks":0,"automatic_accounts":automatic},
                "models":{"limit":limit,"active":models},"ocr":{"limit":limit,"active":ocr}
            }),
        ));
    }
    let host = read(&app, &h, "runtime_capacity").await?;
    Ok(reply(
        200,
        json!({
            "documents":metrics(&host,"documents",&["limit","active","resource_waiting"])?,
            "eip":metrics(&host,"eip",&["limit","active","waiting","manual_tasks","automatic_accounts"])?,
            "models":metrics(&host,"models",&["limit","active"])?,
            "ocr":metrics(&host,"ocr",&["limit","active"])?,
            "native_manual":app.activity.snapshot()
        }),
    ))
}
