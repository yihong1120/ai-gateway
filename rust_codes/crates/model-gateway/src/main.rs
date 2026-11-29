mod access;
mod assets;
mod bootstrap;
mod config;
mod control;
mod gateway;
mod import;
mod storage;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::serve::ListenerExt;
use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use reqwest::Client;
use serde_json::json;

#[derive(Debug)]
struct ApiError {
    status: u16,
    code: &'static str,
    retry_after: Option<i64>,
}
impl ApiError {
    fn new(status: u16, code: &'static str) -> Self {
        Self {
            status,
            code,
            retry_after: None,
        }
    }
    fn rate_limited(window: i64) -> Self {
        Self {
            status: 429,
            code: "ai_access_rate_limited",
            retry_after: Some(window),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (
            StatusCode::from_u16(self.status).unwrap(),
            Json(json!({"detail":{"code":self.code}})),
        )
            .into_response();
        if let Some(seconds) = self.retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.into());
        }
        response
    }
}

type ApiResult<T> = Result<T, ApiError>;
fn unavailable() -> ApiError {
    ApiError::new(503, "ai_access_dependency_unavailable")
}
fn invalid_key() -> ApiError {
    ApiError::new(401, "ai_access_invalid_key")
}
fn denied_model() -> ApiError {
    ApiError::new(403, "ai_access_model_not_allowed")
}
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

struct Service {
    config: config::Config,
    db: storage::Registry,
    client: Client,
    directory: access::Directory,
    control: control::Control,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [] => {}
        [a] if a == "import-sqlite" => {
            return import::run(false)
                .await
                .map_err(|_| "offline registry import failed".into());
        }
        [a, b] if a == "import-sqlite" && b == "--apply" => {
            return import::run(true)
                .await
                .map_err(|_| "offline registry import failed".into());
        }
        [command, output] if command == "export-sqlite" => {
            return import::export(std::path::Path::new(output)).await
                .map_err(|_| "offline registry export failed; check the registry key, leases and new private destination".into());
        }
        _ => {
            return Err(
                "usage: model-gateway [import-sqlite [--apply] | export-sqlite <new-path>]".into(),
            );
        }
    }
    let config = config::Config::load()?;
    let bind = config.listen;
    let state_dir = std::env::var("AI_ACCESS_STATE_DIR")?;
    bootstrap::initialize(
        &config.dsn,
        &config.schema,
        std::path::Path::new(&state_dir),
    )
    .await?;
    let db = storage::Registry::connect(&config.dsn, &config.schema).await?;
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    let control = control::Control::load(&config, &db).await?;
    let service = Arc::new(Service {
        control,
        config,
        db,
        client,
        directory: Default::default(),
    });
    let maintenance = tokio::spawn(control::maintain(service.clone()));
    let listener = tokio::net::TcpListener::bind(bind).await?;
    eprintln!(
        "company AI inference listening on {}",
        listener.local_addr()?
    );
    axum::serve(
        listener.tap_io(|socket| {
            // Stream small SSE chunks promptly even when the peer delays ACKs.
            if let Err(error) = socket.set_nodelay(true) {
                eprintln!("unable to disable Nagle on incoming connection: {error}");
            }
        }),
        gateway::router(service).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    maintenance.abort();
    Ok(())
}

#[cfg(test)]
mod tests;
