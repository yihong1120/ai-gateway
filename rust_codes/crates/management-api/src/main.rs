mod bff;
mod cors;
mod db_management;
mod identity;
mod registry;
mod settings;

use axum::{
    Json, Router,
    extract::Request,
    http::{HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{net::SocketAddr, sync::Arc, time::Duration};

#[derive(Clone)]
struct App {
    db: PgPool,
    redis: redis::Client,
    settings: Arc<settings::Settings>,
    http: reqwest::Client,
    proxy_http: reqwest::Client,
}
struct Error(StatusCode, Value, Option<u64>);

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let public_registry = self.0 == StatusCode::SERVICE_UNAVAILABLE
            && matches!(
                self.1["detail"]["code"].as_str(),
                Some("registry_signing_unavailable" | "enrollment_unavailable")
            );
        let status =
            if self.0.is_server_error() && self.1.get("detail").is_some() && !public_registry {
                StatusCode::INTERNAL_SERVER_ERROR
            } else {
                self.0
            };
        let mut res = (status, Json(self.1)).into_response();
        if let Some(ttl) = self.2 {
            res.headers_mut().insert("retry-after", ttl.into());
        }
        res
    }
}
fn err(status: u16, detail: Value) -> Error {
    Error(
        StatusCode::from_u16(status).unwrap(),
        json!({"detail":detail}),
        None,
    )
}
fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}
// The loopback ingress appends the socket client address as the last X-Forwarded-For hop.
fn client_ip(headers: &axum::http::HeaderMap, peer: SocketAddr) -> Option<std::net::IpAddr> {
    if peer.ip().is_loopback() && headers.get("x-forwarded-proto").is_some() {
        return headers
            .get_all("x-forwarded-for")
            .iter()
            .last()?
            .to_str()
            .ok()?
            .rsplit(',')
            .next()?
            .trim()
            .parse()
            .ok();
    }
    Some(peer.ip())
}
fn internal() -> Error {
    err(500, json!({"code":"internal_server_error"}))
}
async fn response_headers(request: Request, next: Next) -> Response {
    let id = uuid::Uuid::new_v4().to_string();
    let mut response = next.run(request).await;
    if response.status() == StatusCode::INTERNAL_SERVER_ERROR {
        response = (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail":{"code":"internal_server_error","request_id":id}})),
        )
            .into_response();
    }
    response
        .headers_mut()
        .insert("x-request-id", HeaderValue::from_str(&id).unwrap());
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}
fn router(state: App) -> Router {
    Router::new()
        .merge(identity::routes())
        .merge(bff::routes())
        .merge(db_management::routes())
        .route(
            "/deployment-registry/v1/deployments/{deployment_id}",
            get(registry::document),
        )
        .route(
            "/deployment-registry/v1/enrollments/exchange",
            post(registry::exchange),
        )
        .layer(middleware::from_fn(response_headers))
        .layer(middleware::from_fn_with_state(state.clone(), cors::handle))
        .with_state(state)
}
async fn run() -> Result<(), ()> {
    let settings = settings::Settings::load()?;
    let db = PgPoolOptions::new()
        .max_connections(3)
        .acquire_timeout(Duration::from_secs(5))
        .connect_lazy(&settings.database)
        .map_err(|_| ())?;
    {
        let bootstrap = settings::flag("AUTO_CREATE_SCHEMA", false)?;
        let mut con = db.acquire().await.map_err(|_| ())?;
        management_api::schema::ensure(&mut con, bootstrap, bootstrap)
            .await
            .map_err(|_| ())?;
    }
    let redis = redis::Client::open(settings.redis.as_str()).map_err(|_| ())?;
    let mut conn = redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| ())?;
    redis::cmd("PING")
        .query_async::<String>(&mut conn)
        .await
        .map_err(|_| ())?;
    let address = settings.listen;
    let proxy_http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| ())?;
    let app = App {
        proxy_http,
        settings: Arc::new(settings),
        db,
        redis,
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| ())?,
    };
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|_| ())?;
    let cleanup = tokio::spawn(db_management::cleanup::worker(app.db.clone()));
    let worker = tokio::spawn(identity::recovery::worker(app.clone()));
    let result = axum::serve(
        listener,
        router(app).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await;
    cleanup.abort();
    worker.abort();
    result.map_err(|_| ())
}
#[tokio::main]
async fn main() -> std::process::ExitCode {
    if run().await.is_err() {
        eprintln!("Management service configuration or listener unavailable.");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
