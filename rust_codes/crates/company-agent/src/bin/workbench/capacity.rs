//! Administrator view of queue depth and actual admission counters at their owning processes.
use super::*;
use serde::Serialize;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default, Serialize)]
struct Lock {
    acquisitions: u64,
    failures: u64,
    seconds: f64,
    max_seconds: f64,
}
#[derive(Clone, Default)]
pub(super) struct Settings {
    worker: Option<Url>,
    eip: Option<Url>,
    locks: Arc<Mutex<Lock>>,
}
impl Settings {
    pub(super) fn load() -> Result<Self> {
        fn origin(name: &str) -> Result<Option<Url>> {
            let Some(value) = env::var(name).ok().filter(|v| !v.is_empty()) else {
                return Ok(None);
            };
            let url = Url::parse(&value)?;
            anyhow::ensure!(
                url.scheme() == "http"
                    && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
                    && url.port_or_known_default() != Some(0)
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "invalid loopback origin in {name}"
            );
            Ok(Some(url))
        }
        Ok(Self {
            worker: origin("RUST_AGENT_WORKER_METRICS_BASE")?,
            eip: origin("RUST_AGENT_EIP_METRICS_BASE")?,
            ..Default::default()
        })
    }
    pub(super) fn record(&self, duration: Duration, ok: bool) {
        let mut lock = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        if ok {
            lock.acquisitions += 1;
        } else {
            lock.failures += 1;
        }
        let d = duration.as_secs_f64();
        lock.seconds += d;
        lock.max_seconds = lock.max_seconds.max(d);
    }
    fn locks(&self) -> Value {
        let lock = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        if lock.acquisitions + lock.failures == 0 {
            return json!({});
        }
        json!({"global":*lock})
    }
}
const METRICS: Failure = Failure(
    StatusCode::SERVICE_UNAVAILABLE,
    "目前無法取得完整的工作容量指標。",
);

fn group(source: &Value, name: &str, keys: &[&str]) -> Api<Value> {
    let mut result = json!({});
    for &key in keys {
        result[key] = json!(source[name][key].as_u64().ok_or(METRICS)?);
    }
    Ok(result)
}
fn lock_metrics(raw: &Value) -> Api<Value> {
    let mut result = json!({});
    let map = raw.as_object().ok_or(METRICS)?;
    for category in ["global", "job"] {
        if let Some(row) = map.get(category) {
            result[category] = json!({
                "acquisitions":row["acquisitions"].as_u64().ok_or(METRICS)?,"failures":row["failures"].as_u64().ok_or(METRICS)?,
                "seconds":row["seconds"].as_f64().filter(|n|*n>=0.).ok_or(METRICS)?,"max_seconds":row["max_seconds"].as_f64().filter(|n|*n>=0.).ok_or(METRICS)?
            });
        }
    }
    Ok(result)
}
async fn remote(s: &App, base: &Url, path: &str, auth: Option<&HeaderMap>) -> Api<Value> {
    let mut request = s
        .http
        .get(base.join(path).map_err(|_| METRICS)?)
        .timeout(Duration::from_secs(5));
    if let Some(h) = auth {
        for key in [header::AUTHORIZATION, header::COOKIE] {
            if let Some(v) = h.get(&key) {
                request = request.header(&key, v);
            }
        }
    }
    let mut response = request.send().await.map_err(|_| METRICS)?;
    if !response.status().is_success() {
        return Err(METRICS);
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| METRICS)? {
        if data.len() + chunk.len() > 32 * 1024 {
            return Err(METRICS);
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| METRICS)
}
fn worker_counters(input: &Value) -> Api<Value> {
    let mut result = json!({"company_agent":group(input,"company_agent",&["limit","active"])?,"documents":group(input,"documents",&["limit","executing"])?});
    if let Some(models) = input.get("models").filter(|v| !v.is_null()) {
        result["models"] = group(&json!({"models":models}), "models", &["limit", "active"])?;
    }
    if let Some(bridge) = input.get("compatibility").filter(|v| !v.is_null()) {
        result["compatibility"] = json!({"models":group(bridge,"models",&["limit","active"])?,"ocr":group(bridge,"ocr",&["limit","active"])?,"documents":group(bridge,"documents",&["limit","active","waiting"])?});
    }
    Ok(result)
}
pub(super) async fn get_capacity(State(s): State<App>, h: HeaderMap) -> Api<Json<Value>> {
    s.verified_owner(&h, true).await?;
    let settings = &s.workbench.metrics;
    let legacy = if settings.worker.is_none() || settings.eip.is_none() {
        Some(s.host_json(&h, "/agents/capacity", 32 * 1024).await?)
    } else {
        None
    };
    let native = match &settings.worker {
        Some(base) => Some(worker_counters(
            &remote(&s, base, "/capacity", None).await?,
        )?),
        None => None,
    };
    let resources = match &settings.eip {
        Some(base) => remote(&s, base, "/internal/runtime-capacity", Some(&h)).await?,
        None => legacy.as_ref().ok_or(METRICS)?.clone(),
    };
    let queue:(i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE kind='company'),count(*) FILTER(WHERE kind='document') FROM web_jobs WHERE status='queued'").fetch_one(&s.db).await.map_err(|_|DB)?;
    let mut documents = group(
        &resources,
        "documents",
        &["limit", "active", "resource_waiting"],
    )?;
    let (mut company, executing) = if let Some(worker) = &native {
        let mut company = worker["company_agent"].clone();
        company["mutation_locks"] = settings.locks();
        company["max_pending"] = json!(s.workbench.limits.0);
        company["max_pending_per_user"] = json!(s.workbench.limits.1);
        (company, worker["documents"]["executing"].clone())
    } else {
        let host = legacy.as_ref().ok_or(METRICS)?;
        let mut company = group(
            host,
            "company_agent",
            &["limit", "active", "max_pending", "max_pending_per_user"],
        )?;
        company["mutation_locks"] = lock_metrics(&host["company_agent"]["mutation_locks"])?;
        (
            company,
            json!(host["documents"]["executing"].as_u64().ok_or(METRICS)?),
        )
    };
    documents["waiting"] = json!(queue.1);
    documents["executing"] = executing;
    company["waiting"] = json!(queue.0);
    let mut eip = group(
        &resources,
        "eip",
        &[
            "limit",
            "active",
            "waiting",
            "manual_tasks",
            "automatic_accounts",
        ],
    )?;
    if settings.eip.is_some() {
        let manual = group(&resources, "native_manual", &["limit", "active", "waiting"])?;
        let total = eip["manual_tasks"]
            .as_u64()
            .unwrap()
            .checked_add(manual["active"].as_u64().unwrap())
            .and_then(|n| n.checked_add(manual["waiting"].as_u64().unwrap()))
            .ok_or(METRICS)?;
        eip["manual_tasks"] = json!(total);
        eip["native_manual"] = manual;
    }
    let mut out = json!({"company_agent":company,"documents":documents,"eip":eip,"models":group(&resources,"models",&["limit","active"])?,"ocr":group(&resources,"ocr",&["limit","active"])?});
    if let Some(worker) = native {
        out["worker"] = worker;
    }
    Ok(Json(out))
}
