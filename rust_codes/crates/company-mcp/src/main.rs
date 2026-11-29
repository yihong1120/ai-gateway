mod authority;
mod backend;
mod config;
mod service;
use config::Settings;

use anyhow::Result;
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use backend::{Backend, Failure};
use rmcp::transport::{
    streamable_http_server::{session::local::LocalSessionManager, StreamableHttpServerConfig},
    StreamableHttpService,
};
use serde_json::{json, Value};
use std::{net::SocketAddr, sync::Arc};

const PATH: &str = "/company-mcp";
const META: &str = "/.well-known/oauth-protected-resource/company-mcp";

struct Edge {
    settings: Settings,
    backend: Backend,
    catalog: service::Catalog,
}

fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({"code":code}))).into_response()
}

async fn privacy(request: Request, next: Next) -> Response {
    let mut res = next.run(request).await;
    for (k, v) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
    ] {
        res.headers_mut().insert(k, HeaderValue::from_static(v));
    }
    res
}

fn check_network(settings: &Settings, req: &Request, addr: SocketAddr) -> Result<(), Response> {
    // The production ingress replaces X-Forwarded-For with its observed client address.
    let client = match req
        .headers()
        .get_all("x-forwarded-for")
        .iter()
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => addr.ip(),
        [forwarded] if addr.ip().is_loopback() => forwarded
            .to_str()
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or_else(|| error(StatusCode::FORBIDDEN, "network_denied"))?,
        _ => return Err(error(StatusCode::FORBIDDEN, "network_denied")),
    };
    if !settings.networks.iter().any(|n| n.contains(&client)) {
        return Err(error(StatusCode::FORBIDDEN, "network_denied"));
    }
    if req.uri().query().is_some() {
        return Err(error(StatusCode::BAD_REQUEST, "query_not_allowed"));
    }
    let headers = req.headers();
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    if headers.get_all(header::HOST).iter().count() != 1
        || !settings
            .hosts
            .iter()
            .any(|h| host.is_some_and(|v| h.eq_ignore_ascii_case(v)))
    {
        return Err(error(StatusCode::FORBIDDEN, "host_denied"));
    }
    if headers.get_all(header::ORIGIN).iter().count() > 1
        || headers
            .get(header::ORIGIN)
            .is_some_and(|v| v.as_bytes() != settings.origin.as_bytes())
    {
        return Err(error(StatusCode::FORBIDDEN, "origin_denied"));
    }
    Ok(())
}

async fn boundary(
    State(edge): State<Arc<Edge>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    mut req: Request,
    next: Next,
) -> Response {
    if let Err(reply) = check_network(&edge.settings, &req, addr) {
        return reply;
    }
    if req.uri().path() != META {
        let authorization = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let token = authorization
            .and_then(|v| v.split_once(' '))
            .filter(|(kind, _)| kind.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token)
            .filter(|s| !s.is_empty() && s.len() <= 16384 && !s.chars().any(char::is_whitespace));
        let result = match token
            .filter(|_| req.headers().get_all(header::AUTHORIZATION).iter().count() == 1)
        {
            Some(token) => edge
                .backend
                .authorize(&edge.settings, token)
                .await
                .map(|_| service::Assertion(token.to_owned())),
            None => Err(Failure::Authentication),
        };
        match result {
            Ok(assertion) => {
                req.extensions_mut().insert(assertion);
            }
            Err(Failure::Unavailable) => {
                return error(StatusCode::SERVICE_UNAVAILABLE, "authorization_unavailable")
            }
            Err(_) => {
                let mut res = error(StatusCode::UNAUTHORIZED, "authentication_required");
                let challenge = format!(
                    "Bearer resource_metadata=\"{}{META}\", scope=\"company.resources\"",
                    edge.settings.origin
                );
                res.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_str(&challenge).expect("validated URL"),
                );
                return res;
            }
        }
        // The SDK receives only the typed, request-scoped assertion.
        req.headers_mut().remove(header::AUTHORIZATION);
        req.headers_mut().remove(header::COOKIE);
    }
    next.run(req).await
}

async fn metadata(State(edge): State<Arc<Edge>>) -> Json<Value> {
    Json(
        json!({"resource":edge.settings.resource,"authorization_servers":[edge.settings.issuer],"scopes_supported":["company.resources"],"bearer_methods_supported":["header"]}),
    )
}

async fn ready(State(edge): State<Arc<Edge>>) -> Response {
    let reply = edge
        .backend
        .request("health", None, None, &json!({}), None)
        .await;
    if let Ok(value) = reply {
        if value["protocol"] == 1
            && value["resource"] == edge.settings.resource
            && value["issuer"] == edge.settings.issuer
            && value["clients"] == json!(edge.settings.clients)
            && value["tools"] == edge.catalog.digest
        {
            return Json(json!({"status":"ready"})).into_response();
        }
    }
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"status":"not_ready"})),
    )
        .into_response()
}

fn app(edge: Arc<Edge>) -> Router {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_allowed_hosts(edge.settings.hosts.clone())
        .with_allowed_origins([edge.settings.origin.clone()])
        .with_max_request_body_bytes(128 * 1024);
    let server = edge.clone();
    let mcp: StreamableHttpService<service::Resources, LocalSessionManager> =
        StreamableHttpService::new(
            move || Ok(service::Resources(server.clone())),
            Default::default(),
            config,
        );
    Router::new()
        .route_service(PATH, mcp)
        .route(META, get(metadata))
        .route_layer(middleware::from_fn_with_state(edge.clone(), boundary))
        .route(
            "/healthz",
            get(|| async { Json(json!({"status":"ok","service":"company-mcp"})) }),
        )
        .route("/readyz", get(ready))
        .layer(middleware::from_fn(privacy))
        .with_state(edge)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if company_agent::office_reader::reader_command(&args)? {
        return Ok(());
    }
    run()
}
#[tokio::main]
async fn run() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("authority") => return authority::serve().await,
        None => {}
        Some(_) => anyhow::bail!("usage: company-mcp [authority]"),
    }
    let settings = Settings::load()?;
    let backend = config::backend_from_env("COMPANY_MCP_BACKEND_URL")?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", settings.port)).await?;
    let edge = Arc::new(Edge {
        settings,
        backend,
        catalog: service::Catalog::load()?,
    });
    axum::serve(
        listener,
        app(edge).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
