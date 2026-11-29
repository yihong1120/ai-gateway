//! Loopback HTTP/WebSocket listeners for the browser and the Visionnaire BFF.
//! Identity, private model access and all writes stay with the receiving host.
mod chat_assets;
mod company_ai;
mod dashboard;

use anyhow::{Result, ensure};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{
        HeaderMap, HeaderName, HeaderValue, Method, Response, StatusCode, Uri, Version, header,
    },
    response::IntoResponse,
};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioIo},
};
use percent_encoding::percent_decode_str;
use std::net::Ipv4Addr;
use tokio::net::TcpListener;
use tokio::sync::watch;

pub const CHAT_PATH: &str = "/api/visionnaire/chat";
type WebClient = Client<HttpConnector, Body>;

#[derive(Clone, Copy)]
pub struct Ports {
    pub browser: u16,
    pub private: Option<u16>,
    pub host: u16,
    pub private_host: Option<u16>,
    pub agent: Option<u16>,
    pub mcp: Option<u16>,
    pub workbench: Option<u16>,
    pub identity: Option<u16>,
}

impl Ports {
    fn validate(self) -> Result<()> {
        ensure!(
            self.browser != 0
                && self.private != Some(0)
                && self.host != 0
                && self.private_host != Some(0)
                && self.agent != Some(0)
                && self.mcp != Some(0)
                && self.workbench != Some(0)
                && self.identity != Some(0),
            "ports must be between 1 and 65535"
        );
        ensure!(
            self.private != Some(self.browser),
            "browser and private listener require different ports"
        );
        ensure!(
            self.private.is_some() || self.private_host.is_none(),
            "private upstream requires a private listener"
        );
        for target in [
            Some(self.host),
            self.private_host,
            self.agent,
            self.mcp,
            self.workbench,
            self.identity,
        ]
        .into_iter()
        .flatten()
        {
            ensure!(
                target != self.browser && Some(target) != self.private,
                "upstream ports must differ from listening ports"
            );
        }
        Ok(())
    }
}

#[derive(Clone)]
struct Listener {
    private: bool,
    company_ai: Option<company_ai::Bridge>,
    host: u16,
    agent: Option<u16>,
    mcp: Option<u16>,
    workbench: Option<u16>,
    identity: Option<u16>,
    client: WebClient,
}

fn json_error(status: StatusCode, detail: &'static str) -> Response<Body> {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(serde_json::json!({"detail":detail})),
    )
        .into_response()
}

fn path_for_routing(uri: &Uri) -> Option<std::borrow::Cow<'_, str>> {
    if uri.scheme().is_some() || uri.authority().is_some() {
        return None;
    }
    let decoded = percent_decode_str(uri.path()).decode_utf8().ok()?;
    if !decoded.starts_with('/')
        || decoded.starts_with("//")
        || decoded.contains('\\')
        || decoded.chars().any(char::is_control)
        || decoded.split('/').any(|s| s == "." || s == "..")
    {
        return None;
    }
    Some(decoded)
}

fn has_token(headers: &HeaderMap, key: HeaderName, token: &str) -> bool {
    headers
        .get_all(key)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| v.trim().eq_ignore_ascii_case(token))
}

fn remove_hop_headers(headers: &mut HeaderMap) {
    let named: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|v| HeaderName::from_bytes(v.trim().as_bytes()).ok())
        .collect();
    for key in named {
        headers.remove(key);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}

fn websocket_headers(headers: &mut HeaderMap) {
    headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
}

impl Listener {
    async fn request(
        &self,
        mut request: Request,
    ) -> Result<hyper::Response<hyper::body::Incoming>> {
        let authority = format!("127.0.0.1:{}", self.host);
        let path = request.uri().path_and_query().map_or("/", |p| p.as_str());
        *request.uri_mut() = Uri::builder()
            .scheme("http")
            .authority(authority)
            .path_and_query(path)
            .build()?;
        *request.version_mut() = Version::HTTP_11;
        Ok(self.client.request(request).await?)
    }
}

async fn handle(
    State(mut listener): State<Listener>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    mut request: Request,
) -> Response<Body> {
    let Some(path) = path_for_routing(request.uri()) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid path");
    };
    let chat = path == CHAT_PATH
        || path
            .strip_prefix(CHAT_PATH)
            .is_some_and(|s| s.starts_with('/'));
    if chat != listener.private
        || path.starts_with("/internal/stop-company-chat/")
        || path == "/internal/runtime-capacity"
        || path == "/internal/company-mcp"
        || path.starts_with("/internal/company-mcp/")
    {
        return json_error(StatusCode::NOT_FOUND, "Not Found");
    }
    if request.method() == Method::CONNECT {
        return json_error(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed");
    }
    let websocket = request.method() == Method::GET
        && has_token(request.headers(), header::CONNECTION, "upgrade")
        && has_token(request.headers(), header::UPGRADE, "websocket");
    if request
        .headers()
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|v| v.trim().to_ascii_lowercase())
        .any(|name| {
            matches!(
                name.as_str(),
                "authorization"
                    | "cookie"
                    | "origin"
                    | "host"
                    | "forwarded"
                    | "referer"
                    | "content-length"
            ) || name.starts_with("x-forwarded-")
                || name.starts_with("x-company-")
                || name.starts_with("sec-fetch-")
        })
    {
        return json_error(StatusCode::BAD_REQUEST, "Invalid connection headers");
    }
    if company_ai::matches(&path) && !listener.private {
        let path = path.into_owned();
        return company_ai::serve(&listener, peer, request, &path).await;
    }
    if !websocket && request.method() == Method::GET && !listener.private {
        if matches!(path.as_ref(), "/static/loader.js" | "/static/custom.css") {
            return chat_assets::serve(&listener, &path).await;
        }
        if path == "/eip" || path == "/eip/" {
            return dashboard::dashboard(&listener, request).await;
        }
        if let Some(asset) = path.strip_prefix("/eip/assets/") {
            return dashboard::asset(asset);
        }
    }
    if !websocket
        && !listener.private
        && native_job_route(request.method(), &path)
        && let Some(agent) = listener.agent
    {
        listener.host = agent;
    }
    if !websocket
        && !listener.private
        && native_mcp_route(request.method(), &path)
        && let Some(mcp) = listener.mcp
    {
        listener.host = mcp;
    }
    if !websocket && !listener.private {
        if let Some(target) = listener
            .workbench
            .filter(|_| workbench_route(request.method(), &path))
        {
            listener.host = target;
        }
        if let Some(target) = listener
            .identity
            .filter(|_| identity_route(request.method(), &path))
        {
            listener.host = target;
        }
    }
    // Stock WebUI authorises the chat stop. Relay successful explicit stops only;
    // closing a browser tab or dropping an SSE connection leaves durable work running.
    let stop = if request.method() == Method::POST && !listener.private {
        path.strip_prefix("/api/tasks/chat/")
            .and_then(|s| s.strip_suffix("/stop"))
            .and_then(|s| {
                uuid::Uuid::parse_str(s)
                    .ok()
                    .filter(|id| id.to_string() == s)
            })
            .zip(listener.agent)
            .map(|(id, port)| {
                let mut callback = Request::builder()
                    .method(Method::POST)
                    .uri(format!("/internal/stop-company-chat/{id}"))
                    .body(Body::empty())
                    .unwrap();
                for name in [header::AUTHORIZATION, header::COOKIE, header::ORIGIN] {
                    for value in request.headers().get_all(&name) {
                        callback.headers_mut().append(name.clone(), value.clone());
                    }
                }
                (port, callback)
            })
    } else {
        None
    };
    let incoming = websocket.then(|| hyper::upgrade::on(&mut request));
    remove_hop_headers(request.headers_mut());
    if websocket {
        websocket_headers(request.headers_mut());
    }
    let Ok(mut response) = listener.request(request).await else {
        return json_error(StatusCode::BAD_GATEWAY, "Open WebUI unavailable");
    };
    if response.status().is_success()
        && let Some((port, callback)) = stop
    {
        listener.host = port;
        match listener.request(callback).await {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => return r.map(Body::new),
            Err(_) => {
                return json_error(
                    StatusCode::BAD_GATEWAY,
                    "無法確認背景工作是否已停止，請重試。",
                );
            }
        }
    }
    let upgrading = response.status() == StatusCode::SWITCHING_PROTOCOLS;
    if upgrading {
        if !websocket
            || !has_token(response.headers(), header::CONNECTION, "upgrade")
            || !has_token(response.headers(), header::UPGRADE, "websocket")
        {
            return json_error(StatusCode::BAD_GATEWAY, "Unexpected upstream protocol");
        }
        let upstream = hyper::upgrade::on(&mut response);
        if let Some(incoming) = incoming {
            tokio::spawn(async move {
                if let (Ok(client), Ok(host)) = tokio::join!(incoming, upstream) {
                    let _ = tokio::io::copy_bidirectional(
                        &mut TokioIo::new(client),
                        &mut TokioIo::new(host),
                    )
                    .await;
                }
            });
        }
    }
    remove_hop_headers(response.headers_mut());
    if upgrading {
        websocket_headers(response.headers_mut());
    }
    response.map(Body::new)
}

fn native_job_route(method: &Method, path: &str) -> bool {
    match (method, path) {
        (
            &Method::GET,
            "/agents"
            | "/connections"
            | "/connections/"
            | "/connections/app.js"
            | "/connections/app.css"
            | "/agents/app.js"
            | "/agents/app.css"
            | "/agents/eip-document.js"
            | "/agents/eip-document.css"
            | "/agents/jobs"
            | "/agents/nas"
            | "/agents/capacity",
        ) => true,
        _ => {
            let Some(tail) = path.strip_prefix("/agents/") else {
                return false;
            };
            let fields: Vec<_> = tail.split('/').collect();
            if fields.iter().any(|s| s.is_empty()) {
                return false;
            }
            match fields.as_slice() {
                ["jobs" | "artifacts", _]
                | ["jobs", _, "web-sources"]
                | ["eip", _, _]
                | ["eip", _, _, "data"]
                | ["eip", _, _, "attachments", _] => *method == Method::GET,
                ["jobs", _, "cancel" | "followup" | "resume"]
                | ["nas", "bind" | "unlink" | "test"] => *method == Method::POST,
                _ => false,
            }
        }
    }
}

fn native_mcp_route(method: &Method, path: &str) -> bool {
    match (method, path) {
        (&Method::GET, "/agents/mcp" | "/agents/mcp/app.js" | "/agents/mcp/status")
        | (&Method::POST, "/agents/mcp/access") => true,
        _ => {
            let Some(tail) = path.strip_prefix("/agents/mcp/operations/") else {
                return false;
            };
            let mut parts = tail.split('/');
            let id = parts.next();
            let action = parts.next();
            id.is_some_and(|s| !s.is_empty())
                && parts.next().is_none()
                && matches!(
                    (method, action),
                    (&Method::GET, None) | (&Method::POST, Some("start"))
                )
        }
    }
}

fn single_segment(value: &str) -> bool {
    !value.is_empty() && !value.contains('/')
}

fn workbench_route(method: &Method, path: &str) -> bool {
    match (method, path) {
        (
            &Method::POST,
            "/api/v1/eip/link"
            | "/api/v1/eip/unlink"
            | "/api/v1/eip/automatic/pause"
            | "/api/v1/eip/session/restore"
            | "/api/v1/eip/documents"
            | "/api/v1/eip/attachments"
            | "/api/v1/eip/process"
            | "/api/v1/eip/preview"
            | "/api/v1/eip/confirm"
            | "/agents/calendar/preview"
            | "/agents/calendar/confirm",
        )
        | (&Method::GET, "/api/v1/eip/status" | "/api/v1/eip/health") => true,
        (&Method::GET, _) => path
            .strip_prefix("/api/v1/eip/jobs/")
            .is_some_and(single_segment),
        _ => false,
    }
}

fn identity_route(method: &Method, path: &str) -> bool {
    match (method, path) {
        (&Method::GET, "/connections/identity" | "/connections/users")
        | (&Method::POST, "/api/v1/auths/update/password" | "/api/v1/auths/add") => true,
        (&Method::POST, _) => path
            .strip_prefix("/api/v1/users/")
            .and_then(|s| s.strip_suffix("/update"))
            .is_some_and(single_segment),
        (&Method::DELETE, _) => path
            .strip_prefix("/api/v1/users/")
            .is_some_and(single_segment),
        _ => false,
    }
}

// The original DEV middleware uses Starlette route matching, which includes
// a partial match for other HTTP methods. Block those paths before dispatch.
async fn dev_policy(request: Request, next: axum::middleware::Next) -> Response<Body> {
    let restricted = path_for_routing(request.uri()).is_some_and(|path| {
        [Method::GET, Method::POST, Method::DELETE]
            .iter()
            .any(|method| identity_route(method, &path))
    });
    let mut response = if restricted {
        json_error(
            StatusCode::FORBIDDEN,
            "DEV does not manage shared Keycloak accounts.",
        )
    } else {
        next.run(request).await
    };
    response
        .headers_mut()
        .insert("x-ai-environment", HeaderValue::from_static("dev"));
    response
}

fn app(
    private: bool,
    host: u16,
    ports: Ports,
    client: WebClient,
    company_ai: Option<company_ai::Bridge>,
    dev: bool,
) -> Router {
    let router = Router::new().fallback(handle).with_state(Listener {
        private,
        company_ai,
        host,
        agent: ports.agent,
        mcp: ports.mcp,
        workbench: ports.workbench,
        identity: ports.identity,
        client,
    });
    if dev {
        router.layer(axum::middleware::from_fn(dev_policy))
    } else {
        router
    }
}

async fn shutdown(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|flag| *flag).await;
}

pub async fn serve(ports: Ports, stop: watch::Receiver<bool>) -> Result<()> {
    serve_with_profile(ports, false, stop).await
}

pub async fn serve_with_profile(
    ports: Ports,
    dev: bool,
    stop: watch::Receiver<bool>,
) -> Result<()> {
    ports.validate()?;
    ensure!(
        !dev || [
            ports.private,
            ports.private_host,
            ports.agent,
            ports.mcp,
            ports.workbench,
            ports.identity
        ]
        .iter()
        .all(Option::is_none),
        "DEV uses its isolated browser socket and host identity policy"
    );
    let company_ai = company_ai::Bridge::load(ports)?;
    // Both binds finish before either listener starts accepting requests.
    let browser = TcpListener::bind((Ipv4Addr::LOCALHOST, ports.browser)).await?;
    let private = match ports.private {
        Some(port) => Some(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?),
        None => None,
    };
    let client = Client::builder(TokioExecutor::new()).build(HttpConnector::new());
    let browser_server = axum::serve(
        browser,
        app(false, ports.host, ports, client.clone(), company_ai, dev)
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown(stop.clone()));
    if let Some(private) = private {
        let private_server = axum::serve(
            private,
            app(
                true,
                ports.private_host.unwrap_or(ports.host),
                ports,
                client,
                None,
                dev,
            )
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown(stop));
        tokio::try_join!(async { browser_server.await }, async {
            private_server.await
        })?;
    } else {
        browser_server.await?;
    }
    Ok(())
}
