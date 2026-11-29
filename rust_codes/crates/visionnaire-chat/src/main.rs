//! Loopback Visionnaire v1 chat API backed by the configured WebUI and company agent databases.
mod auth;
mod cloud;
mod files;
mod jobs;
mod openwebui;
mod queue;
mod rooms;
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request},
    http::{HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use openwebui::{pipe as webui_pipe, provider as webui_provider, usage as usage_functions};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    env,
    net::SocketAddr,
    path::PathBuf,
    str::FromStr,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use uuid::Uuid;

const MODEL: &str = "company_work_assistant";
const BASE: &str = "/api/visionnaire/chat/v1";
const DEFAULT_TITLE: &str = "新聊天室";
#[derive(Clone)]
struct App {
    host: PgPool,
    usage_functions: Option<Arc<usage_functions::Functions>>,
    agent: PgPool,
    eip: PgPool,
    sources: PathBuf,
    uploads: PathBuf,
    cloud: Option<cloud::Cloud>,
    scope: Arc<Scope>,
    provider: Option<Arc<webui_provider::Provider>>,
    verifier: Arc<Mutex<Option<(String, Arc<gateway_oidc::Verifier>)>>>,
}
struct Scope {
    issuer: String,
    audience: String,
    sub_claim: String,
    persistent_oidc: bool,
    functions: bool,
    native_models: bool,
    native_worker: Option<queue::Worker>,
    admin_bypass: bool,
    bypass: bool,
    queue_limit: i64,
    owner_limit: i64,
    mutation_lock: i64,
    namespace: String,
    nas_key: PathBuf,
    nas_url: String,
    billing_ready: bool,
}
#[derive(Debug)]
struct Error(u16, &'static str);
type Api<T> = Result<T, Error>;
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let mut r = (
            StatusCode::from_u16(self.0).unwrap(),
            Json(json!({"detail":self.1})),
        )
            .into_response();
        if self.0 == 401 {
            r.headers_mut()
                .insert("www-authenticate", HeaderValue::from_static("Bearer"));
        }
        r
    }
}
const DB: Error = Error(503, "暫時無法使用聊天服務。");
const MISSING: Error = Error(404, "找不到聊天室。");
const INVALID: Error = Error(422, "聊天請求格式不正確。");
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}
fn opt(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_owned())
}
fn flag(key: &str, default: bool) -> bool {
    env::var(key)
        .map(|s| s.eq_ignore_ascii_case("true"))
        .unwrap_or(default)
}
fn schema(name: &str, prefix: &str) -> Result<String> {
    let s = opt(name, prefix);
    ensure!(
        s.len() <= 63
            && (s == prefix
                || s.strip_prefix(&format!("{prefix}_"))
                    .is_some_and(|v| !v.is_empty()
                        && v.bytes()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'))),
        "invalid schema"
    );
    Ok(s)
}
fn pool(dsn: &str, schema: &str) -> Result<PgPool> {
    let options = PgConnectOptions::from_str(dsn)
        .map_err(|_| anyhow::anyhow!("invalid PostgreSQL URL"))?
        .options([
            ("search_path", schema),
            ("lock_timeout", "5000"),
            ("statement_timeout", "30000"),
        ]);
    Ok(PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(5))
        .connect_lazy_with(options))
}
fn router(app: App) -> Router {
    let chat = Router::new()
        .route("/chats", get(rooms::list).post(rooms::create))
        .route("/chats/{id}", get(rooms::detail))
        .route("/chats/{id}/attachments", post(files::upload))
        .route("/chats/{id}/messages", post(rooms::send))
        .route("/jobs/{id}", get(jobs::get))
        .route("/jobs/{id}/cancel", post(jobs::cancel))
        .route("/artifacts/{id}", get(jobs::artifact));
    Router::new()
        .nest(BASE, chat)
        .merge(webui_provider::routes(&app))
        .layer(DefaultBodyLimit::max(files::MAX_BYTES + 65536))
        .layer(middleware::from_fn(|req: Request, next: Next| async move {
            let mut r = next.run(req).await;
            for (name, value) in [
                ("cache-control", "no-store"),
                ("referrer-policy", "no-referrer"),
                ("x-content-type-options", "nosniff"),
            ] {
                r.headers_mut()
                    .insert(name, HeaderValue::from_static(value));
            }
            r
        }))
        .with_state(app)
}
fn settings() -> Result<App> {
    let dsn = env::var("DATABASE_URL").context("set DATABASE_URL for Open WebUI")?;
    let agent_dsn = opt("COMPANY_AGENT_DATABASE_URL", &dsn);
    let schema_name = schema("COMPANY_AGENT_DB_SCHEMA", "company_agent")?;
    let data = PathBuf::from(
        env::var("DATA_DIR").context("set DATA_DIR to the existing WebUI data root")?,
    );
    ensure!(data.is_absolute(), "DATA_DIR must be absolute");
    let file_config = env::var("COMPANY_AGENT_CONFIG")
        .ok()
        .filter(|p| !p.is_empty())
        .map(|p| {
            std::fs::read(p)
                .and_then(|b| serde_json::from_slice::<Value>(&b).map_err(std::io::Error::other))
        })
        .transpose()?
        .unwrap_or(Value::Null);
    let queue_limit = file_config["max_pending_jobs"].as_i64().unwrap_or(500);
    let owner_limit = file_config["max_pending_per_user"].as_i64().unwrap_or(20);
    ensure!(queue_limit > 0 && owner_limit > 0, "invalid queue limits");
    let sources = data.join("company_agent_sources");
    let uploads = PathBuf::from(
        env::var("UPLOAD_DIR").unwrap_or_else(|_| data.join("uploads").to_string_lossy().into()),
    );
    ensure!(uploads.is_absolute(), "upload root must be absolute");
    let key = Sha256::digest(format!("{schema_name}:mutations"));
    let mutation_lock = i64::from_be_bytes(key[0..8].try_into()?);
    let billing_ready = queue::billing_ready();
    Ok(App {
        provider: webui_provider::Provider::load()?,
        usage_functions: usage_functions::Functions::load()?,
        host: pool(&dsn, &opt("DATABASE_SCHEMA", "public"))?,
        agent: pool(&agent_dsn, &schema_name)?,
        eip: pool(
            &opt("EIP_DATABASE_URL", &dsn),
            &schema("EIP_DB_SCHEMA", "eip")?,
        )?,
        sources,
        uploads,
        cloud: cloud::Cloud::load()
            .map_err(|_| anyhow::anyhow!("invalid WebUI object storage configuration"))?,
        scope: Arc::new(Scope {
            issuer: opt("OPENID_PROVIDER_URL", ""),
            audience: opt("COMPANY_AGENT_VISIONNAIRE_AUDIENCE", ""),
            sub_claim: opt("OAUTH_SUB_CLAIM", "sub"),
            persistent_oidc: flag("ENABLE_PERSISTENT_CONFIG", true)
                && flag("ENABLE_OAUTH_PERSISTENT_CONFIG", false),
            native_worker: flag("RUST_AGENT_NATIVE_ONLY", false).then(|| {
                queue::Worker::new(&schema_name, file_config["orchestration_mode"] != "chat")
            }),
            native_models: flag("RUST_WEBUI_NATIVE_MODELS", false),
            functions: flag("ENABLE_PLUGINS", true) && flag("ENABLE_FUNCTIONS", true),
            admin_bypass: flag(
                "BYPASS_ADMIN_ACCESS_CONTROL",
                flag("ENABLE_ADMIN_WORKSPACE_CONTENT_ACCESS", true),
            ),
            bypass: flag("BYPASS_MODEL_ACCESS_CONTROL", false),
            nas_key: data.join("company_agent/nas.key"),
            nas_url: opt("COMPANY_AGENT_NAS_URL", ""),
            queue_limit,
            owner_limit,
            mutation_lock,
            namespace: files::namespace(&agent_dsn, &schema_name)?,
            billing_ready,
        }),
        verifier: Default::default(),
    })
}
#[tokio::main]
async fn main() -> Result<()> {
    let bind: SocketAddr = opt("RUST_VISIONNAIRE_CHAT_LISTEN", "127.0.0.1:18082").parse()?;
    ensure!(bind.ip().is_loopback(), "bind Visionnaire API to loopback");
    let state = settings()?;
    let listener = tokio::net::TcpListener::bind(bind).await?;
    if let Some(file) = env::var_os("RUST_AGENT_PIPE_SOCKET") {
        let (socket, _lease) = webui_pipe::bind(std::path::Path::new(&file))?;
        let private = webui_pipe::router(state.clone());
        tokio::select! {
            res=async{axum::serve(socket,private).await}=>res?,
            res=async{axum::serve(listener,router(state)).await}=>res?,
            _=tokio::signal::ctrl_c()=>{},
        }
    } else {
        axum::serve(listener, router(state))
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await?;
    }
    Ok(())
}
