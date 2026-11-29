use clap::Parser;
use std::path::PathBuf;
/// Serve the manual operations of the signed-in WebUI document workbench.
#[derive(Parser)]
struct Config {
    /// Run one private synthetic event using the explicitly named bound account and persistent journal.
    #[arg(long, value_name = "YYYY-MM-DD")]
    private_calendar_canary: Option<chrono::NaiveDate>,
    /// Remove only the unchanged, receipted canary selected above.
    #[arg(long, requires = "private_calendar_canary")]
    retire_canary: bool,
    #[arg(
        long,
        env = "RUST_EIP_WORKBENCH_LISTEN",
        default_value = "127.0.0.1:18093"
    )]
    listen: std::net::SocketAddr,
    #[arg(long, env = "RUST_EIP_HOST_SOCKET")]
    socket: Option<PathBuf>,
    #[arg(
        long,
        env = "COMPANY_AGENT_WEBUI_URL",
        default_value = "http://127.0.0.1:8080"
    )]
    host: String,
    #[arg(long, env = "EIP_WEBUI_ORIGIN")]
    origin: Option<String>,
    #[arg(long, env = "EIP_MAX_CONCURRENT_JOBS", default_value_t = 4)]
    concurrency: usize,
    /// Scan consented EIP folders into the durable work queue on a standalone deployment.
    #[arg(long, env = "EIP_STANDALONE_DISCOVERY", default_value_t = false)]
    standalone_discovery: bool,
    /// Deliver consented documents using local WebUI storage.
    #[arg(long, env = "EIP_STANDALONE_DELIVERY", default_value_t = false)]
    standalone_delivery: bool,
}

mod automatic_scan;
mod bindings;
mod calendar;
mod document_jobs;
mod document_policy;
mod health;
mod host;
mod output_repair;
mod sessions;
mod webui;
use axum::{
    Json, Router,
    extract::{OriginalUri, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::NaiveDate;
use company_netask::{AccountStore, Session};
use document_workflow::{catalog::OutputCatalog, manual::ManualJobs};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use tokio::sync::{Mutex, Semaphore};

#[derive(Debug)]
struct Error(u16, String);
impl Error {
    fn host() -> Self {
        Self(502, "EIP 公文處理服務暫時無法連線。".into())
    }
    fn invalid(msg: &str) -> Self {
        Self(422, msg.into())
    }
    fn stale() -> Self {
        Self(400, "附件已過期，請重新查詢。".into())
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (
            StatusCode::from_u16(self.0).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"detail":self.1})),
        )
            .into_response()
    }
}
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::host()
    }
}
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone)]
struct App {
    catalog: OutputCatalog,
    calendar: calendar::Calendar,
    bridge: host::Bridge,
    jobs: ManualJobs,
    http: reqwest::Client,
    base: String,
    origin: Option<String>,
    accounts: AccountStore,
    webui: Option<sqlx::PgPool>,
    sessions: Arc<Mutex<HashMap<String, (String, Arc<Session>, f64)>>>,
    live: sessions::Sessions,
    slots: Arc<Semaphore>,
    activity: health::ManualActivity,
    scan: Option<automatic_scan::Monitor>,
    outputs: Option<output_repair::Monitor>,
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn origin(host: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(host) else {
        return false;
    };
    url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port_or_known_default() != Some(0)
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
}

impl App {
    async fn host_request(&self, h: &HeaderMap, path: &str) -> Result<(u16, Value)> {
        let req = self.credentials(h, self.http.get(format!("{}{path}", self.base)))?;
        let resp = req.send().await.map_err(|_| Error::host())?;
        let status = resp.status().as_u16();
        let data = resp.json::<Value>().await.unwrap_or(Value::Null);
        Ok((status, data))
    }
    async fn owner(&self, h: &HeaderMap) -> Result<String> {
        self.verified(h, false).await
    }
    async fn verified(&self, h: &HeaderMap, admin: bool) -> Result<String> {
        let (status, v) = self.host_request(h, "/api/v1/auths/").await?;
        if matches!(status, 401 | 403) {
            return Err(Error(
                status,
                v["detail"].as_str().unwrap_or("Unauthorized").into(),
            ));
        }
        if status != 200 {
            return Err(Error::host());
        }
        if !matches!(v["role"].as_str(), Some("user" | "admin")) {
            return Err(Error(
                403,
                "你的 Open WebUI 帳號尚未獲准使用 EIP 工作台，請聯絡管理員。".into(),
            ));
        }
        if admin && v["role"] != "admin" {
            return Err(Error(403, "需要管理員權限。".into()));
        }
        v["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(Error::host)
    }
    fn action(&self, h: &HeaderMap) -> Result<()> {
        let fallback = format!(
            "http://{}",
            h.get(header::HOST)
                .and_then(|x| x.to_str().ok())
                .unwrap_or("")
        );
        if h.get_all(header::ORIGIN).iter().count() != 1
            || h.get_all("x-eip-action").iter().count() != 1
            || h.get(header::ORIGIN).and_then(|v| v.to_str().ok())
                != Some(self.origin.as_deref().unwrap_or(&fallback))
            || h.get("x-eip-action").and_then(|v| v.to_str().ok()) != Some("1")
        {
            return Err(Error(403, "請從本站 EIP 連結頁操作。".into()));
        }
        Ok(())
    }
    async fn link(&self, owner: &str) -> Result<Link> {
        if self.bridge.0.is_none() {
            return self.live.link(self, owner, false).await;
        }
        let v = self.bridge.value(owner, "session", json!({})).await?;
        serde_json::from_value(v).map_err(|_| Error::host())
    }
    async fn native(&self, owner: &str, link: &Link) -> Result<Option<Arc<Session>>> {
        if self.bridge.0.is_none() {
            return self.live.current(self, owner, link).await.map(Some);
        }
        let Some(binding) = &link.binding else {
            return Ok(None);
        };
        {
            let mut cache = self.sessions.lock().await;
            cache.retain(|_, (_, _, expiry)| *expiry > now());
            if let Some((_, s, _)) = cache.get(owner).filter(|(g, _, _)| g == binding) {
                return Ok(Some(s.clone()));
            }
        }
        let session = self
            .accounts
            .session(owner, binding)
            .await
            .map_err(|_| Error::host())?;
        if session.identity() != link.identity {
            return Err(Error::stale());
        }
        let session = Arc::new(session);
        self.sessions.lock().await.insert(
            owner.into(),
            (binding.clone(), session.clone(), link.expires),
        );
        Ok(Some(session))
    }
}

#[derive(Clone, Deserialize)]
struct Link {
    generation: String,
    binding: Option<String>,
    identity: String,
    expires: f64,
    legacy_count: i64,
    busy: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Documents {
    folder: String,
    start: NaiveDate,
    end: NaiveDate,
    #[serde(default)]
    page: u16,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attachment {
    handle: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Process {
    handles: Vec<String>,
    #[serde(default)]
    instruction: String,
}

async fn documents(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Documents>,
) -> Result<Json<Value>> {
    app.action(&h)?;
    let owner = app.owner(&h).await?;
    if !matches!(q.folder.as_str(), "inbox" | "sign" | "notify" | "sent")
        || !(0..=366).contains(&(q.end - q.start).num_days())
        || q.page > 500
    {
        return Err(Error::invalid("document date window or page is invalid"));
    }
    let link = app.link(&owner).await?;
    let rows=match app.native(&owner,&link).await? {
        Some(session)=>session.documents(&q.folder,Some(&q.start.to_string()),Some(&q.end.to_string()),q.page).await.map_err(|_|Error::host())?,
        None=>app.bridge.value(&owner,"documents",json!({"generation":link.generation,"folder":q.folder,"start":q.start.to_string(),"end":q.end.to_string(),"page":q.page})).await?,
    };
    if app.bridge.0.is_none() {
        app.live.current(&app, &owner, &link).await?;
    }
    let rows = rows.as_array().ok_or_else(Error::host)?;
    let handles = app
        .jobs
        .handles(&owner, &link.generation, link.expires, "doc", rows)
        .await
        .map_err(|_| Error::host())?;
    let items = rows
        .iter()
        .zip(handles)
        .map(|(row, k)| json!({"subject":row["subject"],"date":row["date"],"handle":k}))
        .collect::<Vec<_>>();
    Ok(Json(
        json!({"documents":items,"page":q.page,"has_more":items.len()==20}),
    ))
}

async fn attachments(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Attachment>,
) -> Result<Json<Value>> {
    app.action(&h)?;
    let owner = app.owner(&h).await?;
    let link = app.link(&owner).await?;
    if q.handle.trim().is_empty() || q.handle.chars().count() > 200 {
        return Err(Error::invalid("Invalid document handle."));
    }
    if app.bridge.0.is_none() && !q.handle.starts_with("native-") {
        return Err(Error::stale());
    }
    let doc = if q.handle.starts_with("native-") {
        app.jobs
            .lookup(&owner, &link.generation, "doc", &[q.handle])
            .await
            .map_err(|_| Error::stale())?
            .remove(0)
    } else {
        app.bridge
            .value(
                &owner,
                "legacy_doc",
                json!({"generation":link.generation,"handle":q.handle}),
            )
            .await?
    };
    let rows = match app.native(&owner, &link).await? {
        Some(s) => s
            .document_detail(
                doc["id"].as_str().ok_or_else(Error::host)?,
                doc["folder"].as_str().ok_or_else(Error::host)?,
            )
            .await
            .map_err(|_| Error::host())?["attachments"]
            .clone(),
        None => {
            app.bridge
                .value(
                    &owner,
                    "attachments",
                    json!({"generation":link.generation,"document":doc}),
                )
                .await?
        }
    };
    if app.bridge.0.is_none() {
        app.live.current(&app, &owner, &link).await?;
    }
    let mut rows = rows.as_array().ok_or_else(Error::host)?.clone();
    for row in &mut rows {
        row["document"] = doc.clone()
    }
    let handles = app
        .jobs
        .handles(&owner, &link.generation, link.expires, "file", &rows)
        .await
        .map_err(|_| Error::host())?;
    let items = rows
        .iter()
        .zip(handles)
        .map(|(row, k)| json!({"name":row["name"],"handle":k}))
        .collect::<Vec<_>>();
    Ok(Json(json!({"attachments":items})))
}

async fn process(
    State(app): State<App>,
    h: HeaderMap,
    Json(mut q): Json<Process>,
) -> Result<Json<Value>> {
    app.action(&h)?;
    let owner = app.owner(&h).await?;
    q.handles = q.handles.into_iter().map(|s| s.trim().to_owned()).collect();
    q.instruction = q.instruction.trim().into();
    if !(1..=10).contains(&q.handles.len())
        || q.handles
            .iter()
            .any(|s| s.is_empty() || s.chars().count() > 200)
        || q.handles.iter().collect::<HashSet<_>>().len() != q.handles.len()
        || q.instruction.chars().count() > 4000
    {
        return Err(Error::invalid("Invalid document processing request."));
    }
    let link = app.link(&owner).await?;
    if link.busy {
        return Err(Error(409, "已有公文工作執行中，請等待完成。".into()));
    }
    let mut resolved = Vec::new();
    let native: Vec<_> = q
        .handles
        .iter()
        .filter(|k| k.starts_with("native-"))
        .cloned()
        .collect();
    let legacy: Vec<_> = q
        .handles
        .iter()
        .filter(|k| !k.starts_with("native-"))
        .cloned()
        .collect();
    let items = app
        .jobs
        .lookup(&owner, &link.generation, "file", &native)
        .await
        .map_err(|_| Error::stale())?;
    let mut known = native.into_iter().zip(items).collect::<HashMap<_, _>>();
    if !legacy.is_empty() {
        if app.bridge.0.is_none() {
            return Err(Error::stale());
        }
        let old = app
            .bridge
            .value(
                &owner,
                "legacy",
                json!({"generation":link.generation,"handles":legacy}),
            )
            .await?;
        let old = old
            .as_array()
            .filter(|x| x.len() == legacy.len())
            .ok_or_else(Error::stale)?;
        known.extend(legacy.into_iter().zip(old.iter().cloned()));
    }
    for k in &q.handles {
        resolved.push(known.remove(k).ok_or_else(Error::stale)?)
    }
    let native_job = if app.bridge.0.is_none() {
        Some(document_jobs::prepare(&app, &h, &owner, &q.instruction).await?)
    } else {
        None
    };
    let plan = json!({"selected":resolved,"instruction":q.instruction});
    let id = app
        .jobs
        .admit(&owner, &link.generation, &plan, link.legacy_count)
        .await
        .map_err(|e| {
            if e.to_string().starts_with("已有") {
                Error(409, e.to_string())
            } else {
                Error::host()
            }
        })?;
    let job = id.clone();
    let mut task = app.activity.start();
    tokio::spawn(async move {
        let mut current = json!({"status":"running","progress":"正在下載 EIP 附件；Word 將先進行隔離轉換","result":"","source_ids":[]});
        if run_job(
            &app,
            &owner,
            &job,
            &link.generation,
            &plan,
            &mut current,
            &mut task,
            native_job.as_ref(),
        )
        .await
        .is_err()
        {
            if native_job.is_some() && current["files"].as_array().is_some_and(|v| !v.is_empty()) {
                current["status"] = json!("partial");
                current["progress"] = json!("部分文件已完成，點此查看可下載檔案。");
            } else {
                current["status"] = json!("error");
                current["progress"] = json!("公文處理中止，請檢查服務狀態。");
            }
            let _ = app.jobs.update(&owner, &job, &current).await;
        }
    });
    Ok(Json(json!({"job_id":id})))
}

async fn record(app: &App, owner: &str, id: &str, value: &Value) -> Result<()> {
    app.jobs
        .update(owner, id, value)
        .await
        .map_err(|_| Error::host())
}
async fn run_job(
    app: &App,
    owner: &str,
    id: &str,
    generation: &str,
    plan: &Value,
    current: &mut Value,
    task: &mut health::Task,
    native_job: Option<&document_jobs::Context>,
) -> Result<()> {
    let _slot = app.slots.acquire().await.map_err(|_| Error::host())?;
    task.acquired();
    record(app, owner, id, current).await?;
    if let Some(ctx) = native_job {
        return document_jobs::run(app, owner, id, generation, plan, current, ctx).await;
    }
    let items = plan["selected"].as_array().ok_or_else(Error::host)?;
    let mut ids = Vec::new();
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut by_doc = HashMap::new();
    for item in items {
        let link = app.link(owner).await?;
        if link.generation != generation {
            return Err(Error::stale());
        }
        let name = item["name"].as_str().ok_or_else(Error::stale)?;
        let ext = std::path::Path::new(name)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "docx" | "doc" | "odt" | "pdf") {
            return Err(Error::stale());
        }
        let temp = tempfile::tempdir()?;
        let path = temp.path().join(format!("source.{ext}"));
        app.bridge.download(owner, generation, item, &path).await?;
        let pdf = document_workflow::office::normalize(&path, None)
            .await
            .map_err(|_| Error::host())?;
        let stem = std::path::Path::new(name)
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(Error::stale)?;
        let source = app
            .bridge
            .source(
                owner,
                generation,
                id,
                item,
                &pdf.path,
                &format!("{stem}.pdf"),
            )
            .await?;
        let parent = item["document"]["id"].as_str().ok_or_else(Error::stale)?;
        let i = *by_doc.entry(parent).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[i].push(source.clone());
        ids.push(source);
        current["source_ids"] = json!(ids);
        record(app, owner, id, current).await?;
    }
    if app.link(owner).await?.generation != generation {
        return Err(Error::stale());
    }
    let mut events = app
        .bridge
        .open(
            owner,
            "analyze",
            json!({"job":id,"ids":ids,"groups":groups,"instruction":plan["instruction"]}),
        )
        .await?;
    let result = loop {
        let event = host::line(&mut events).await?;
        if let Some(value) = event.get("value") {
            break value.clone();
        }
        current["progress"] = json!(event["progress"].as_str().ok_or_else(Error::host)?);
        record(app, owner, id, current).await?;
    };
    let status = result["status"].as_str().ok_or_else(Error::host)?;
    let message = match status {
        "done" => "已完成；點此查看結果與下載",
        "attention" => "文件完成，提醒待確認；點此下載檔案與查看原因",
        "partial" => "部分完成；點此下載成功檔案並查看未完成原因",
        "error" => "未完成；點此查看原因",
        _ => return Err(Error::host()),
    };
    for (key, default) in [
        ("files", json!([])),
        ("errors", json!([])),
        ("notices", json!([])),
        ("warnings", json!([])),
        ("orchestration", json!({})),
        ("summary", json!("")),
    ] {
        current[key] = result.get(key).cloned().unwrap_or(default)
    }
    current["status"] = json!(status);
    current["progress"] = json!(message);
    current["result"] = result["message"].clone();
    record(app, owner, id, current).await
}

fn reply(status: u16, data: Value) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
        [(header::CACHE_CONTROL, "no-store")],
        Json(data),
    )
        .into_response()
}

async fn job(State(app): State<App>, h: HeaderMap, Path(id): Path<String>) -> Result<Response> {
    let owner = app.owner(&h).await?;
    if !id.starts_with("native-") {
        if app.bridge.0.is_none() {
            return Err(Error(404, "資料不存在、已過期，或不屬於目前帳號。".into()));
        }
        let v = app
            .bridge
            .value(&owner, "legacy_job", json!({"id":id}))
            .await?;
        if v.is_null() {
            return Err(Error(404, "資料不存在、已過期，或不屬於目前帳號。".into()));
        }
        return Ok(reply(200, v));
    }
    let value = app
        .jobs
        .job(&owner, &id)
        .await
        .map_err(|_| Error::host())?
        .ok_or_else(|| Error(404, "資料不存在、已過期，或不屬於目前帳號。".into()))?;
    Ok(reply(200, value))
}

#[derive(Deserialize)]
struct History {
    automatic_page: Option<i64>,
    automatic_page_size: Option<i64>,
}

async fn status(
    State(app): State<App>,
    h: HeaderMap,
    Query(query): Query<History>,
) -> Result<Response> {
    let owner = app.owner(&h).await?;
    let page = query.automatic_page.unwrap_or(1);
    let size = query.automatic_page_size.unwrap_or(5);
    if !(1..=1_000_000).contains(&page) || !(1..=20).contains(&size) {
        return Err(Error::invalid("無效的自動處理分頁。"));
    }
    let tracking = std::env::var("EIP_TRACKING_REMINDER_ACCOUNTS").unwrap_or_default();
    let mut data = app
        .catalog
        .workbench_status(&owner, page, size, &tracking)
        .await
        .map_err(|_| Error::host())?;
    let host = if app.bridge.0.is_some() {
        app.bridge.value(&owner, "session_view", json!({})).await?
    } else {
        app.live.view(&app, &owner).await?
    };
    for key in ["linked", "account", "expires"] {
        data[key] = host[key].clone();
    }
    let mut jobs = host["jobs"].as_array().cloned().ok_or_else(Error::host)?;
    jobs.extend(app.jobs.list(&owner).await.map_err(|_| Error::host())?);
    data["jobs"] = json!(jobs);
    Ok(reply(200, data))
}

async fn serve(
    c: Config,
    accounts: AccountStore,
    live: sessions::Sessions,
) -> document_workflow::Result<()> {
    if !c.listen.ip().is_loopback() || !origin(&c.host) || c.concurrency == 0 {
        return Err("Invalid EIP workbench configuration.".into());
    }
    let webui = webui::pool()?;
    let scanning = c.standalone_discovery || c.standalone_delivery;
    if scanning && (c.socket.is_some() || webui.is_none() || c.concurrency > 32) {
        return Err(
            "Standalone discovery requires stock WebUI PostgreSQL and 1–32 account slots.".into(),
        );
    }
    if c.standalone_delivery {
        if std::env::var("OFFICIAL_DOCUMENT_LITELLM_API_KEY")
            .unwrap_or_default()
            .trim()
            .is_empty()
        {
            return Err(
                "Standalone delivery requires the dedicated document model credential.".into(),
            );
        }
        let uploads = document_jobs::local_outputs::root()
            .map_err(|_| "Local WebUI uploads directory is required for delivery.")?;
        tempfile::NamedTempFile::new_in(uploads)
            .map_err(|_| "The WebUI uploads directory must be writable for delivery.")?;
    }
    let catalog = OutputCatalog::from_env().await?;
    let (jobs, _lease) = ManualJobs::start(catalog.clone()).await?;
    if c.socket.is_none() {
        live.supervise();
    }
    let app = App {
        live,
        catalog,
        calendar: calendar::Calendar::from_env()?,
        bridge: host::Bridge(c.socket),
        jobs,
        http: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(15))
            .build()?,
        base: c.host.trim_end_matches('/').into(),
        origin: c.origin,
        accounts,
        webui,
        outputs: c.standalone_delivery.then(output_repair::Monitor::new),
        scan: scanning.then(|| automatic_scan::Monitor::new(c.standalone_delivery)),
        sessions: Default::default(),
        slots: Arc::new(Semaphore::new(c.concurrency)),
        activity: health::ManualActivity::new(c.concurrency),
    };
    let listener = tokio::net::TcpListener::bind(c.listen).await?;
    let scan = app
        .scan
        .clone()
        .zip(app.webui.clone())
        .map(|(monitor, db)| {
            let catalog = app.catalog.clone();
            let accounts = app.accounts.clone();
            let delivery = c.standalone_delivery.then(|| app.clone());
            tokio::spawn(async move {
                monitor
                    .supervise(catalog, accounts, db, c.concurrency, delivery)
                    .await
            })
        });
    let outputs = app
        .outputs
        .clone()
        .map(|monitor| tokio::spawn(monitor.supervise(app.clone())));
    let router = Router::new()
        .merge(calendar::routes())
        .merge(bindings::routes())
        .route("/api/v1/eip/documents", post(documents))
        .route("/api/v1/eip/attachments", post(attachments))
        .route("/api/v1/eip/process", post(process))
        .route("/api/v1/eip/status", get(status))
        .route("/api/v1/eip/health", get(health::workers))
        .route("/internal/runtime-capacity", get(health::capacity))
        .route("/api/v1/eip/jobs/{id}", get(job))
        .with_state(app);
    let result = axum::serve(listener, router).await;
    for worker in [scan, outputs].into_iter().flatten() {
        worker.abort();
        let _ = worker.await;
    }
    result?;
    Ok(())
}
async fn run() -> document_workflow::Result<()> {
    let config = Config::parse();
    let accounts = AccountStore::from_env().await?;
    if let Some(day) = config.private_calendar_canary {
        calendar::canary::run(&accounts, day, config.retire_canary).await?;
        return Ok(());
    }
    serve(config, accounts, sessions::Sessions::new()).await
}
#[cfg(test)]
#[tokio::test]
#[ignore = "runs the normal HTTP server for the private PostgreSQL/stock WebUI fixture"]
async fn standalone_http_entry() {
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::str::FromStr;
    let Ok(port) = std::env::var("WORKBENCH_FIXTURE_NETASK_PORT") else {
        return;
    };
    let port: u16 = port.parse().unwrap();
    let dsn = std::env::var("EIP_DATABASE_URL").unwrap();
    assert_eq!(
        std::env::var("EIP_DB_SCHEMA").unwrap(),
        "eip_native_fixture"
    );
    assert!(dsn.contains("?host=/") && port >= 1024);
    let options = PgConnectOptions::from_str(&dsn)
        .unwrap()
        .options([("search_path", "eip_native_fixture")]);
    let db = PgPoolOptions::new()
        .max_connections(3)
        .connect_with(options)
        .await
        .unwrap();
    let accounts = AccountStore::for_loopback_test(db, AccountStore::key_path().unwrap(), port);
    if let Ok(day) = std::env::var("WORKBENCH_FIXTURE_CANARY_DAY") {
        calendar::canary::run(&accounts, day.parse().unwrap(), std::env::var_os("WORKBENCH_FIXTURE_RETIRE_CANARY").is_some())
            .await
            .unwrap();
        return;
    }
    serve(
        Config::parse_from(["eip-workbench"]),
        accounts,
        sessions::Sessions::for_fixture(port),
    )
    .await
    .unwrap();
}
#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("EIP workbench is unavailable.");
            std::process::ExitCode::FAILURE
        }
    }
}
