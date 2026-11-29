//! Public Company AI bridge. Only the server may assert a client address or a WebUI subject.
use super::*;
use axum::{Json, body::to_bytes};
use company_ai_protocol::chat_attribution_header;
use futures::StreamExt;
use http_body_util::{BodyExt, Limited};
use serde_json::{Value, json};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    env,
    net::{IpAddr, SocketAddr},
    str::FromStr,
    time::Duration,
};

#[derive(Clone)]
pub(super) struct Bridge {
    port: u16,
    proof: HeaderValue,
    proxy: Option<IpAddr>,
    users: Option<PgPool>,
}
impl Bridge {
    pub(super) fn load(ports: Ports) -> Result<Option<Self>> {
        if env::var("AI_ACCESS_ENABLED").as_deref() != Ok("true") {
            return Ok(None);
        }
        let url = url::Url::parse(&env::var("AI_ACCESS_BRIDGE_URL")?)?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| anyhow::anyhow!("missing bridge port"))?;
        let original = env::var("AI_ACCESS_BRIDGE_URL")?;
        ensure!(
            url.scheme() == "http"
                && url.host_str() == Some("127.0.0.1")
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/"
                && (original == "http://127.0.0.1"
                    || original == format!("http://127.0.0.1:{port}"))
                && port > 0
                && port != ports.host
                && port != ports.browser
                && Some(port) != ports.private
                && Some(port) != ports.private_host,
            "invalid loopback Company AI bridge endpoint"
        );
        let key = env::var("AI_ACCESS_BRIDGE_KEY")?;
        ensure!(
            key.len() >= 32 && key.bytes().all(|b| (33..=126).contains(&b)),
            "invalid Company AI bridge credential"
        );
        let mut proof = HeaderValue::from_str(&key)?;
        proof.set_sensitive(true);
        let proxy = env::var("RUST_WEBUI_AI_PROXY_PEER")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| v.parse::<IpAddr>())
            .transpose()?;
        ensure!(
            proxy.is_none_or(|ip| ip.is_loopback()),
            "Company AI reverse proxy must connect from loopback"
        );
        let users = env::var("DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|dsn| -> Result<PgPool> {
                let scheme = env::var("DATABASE_SCHEMA").unwrap_or_else(|_| "public".into());
                ensure!(
                    !scheme.is_empty()
                        && scheme.len() <= 63
                        && scheme
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                    "invalid WebUI schema"
                );
                let dsn = dsn
                    .replacen("postgresql+psycopg://", "postgresql://", 1)
                    .replacen("postgresql+asyncpg://", "postgresql://", 1);
                let opts = PgConnectOptions::from_str(&dsn)
                    .map_err(|_| anyhow::anyhow!("invalid WebUI PostgreSQL configuration"))?
                    .options([
                        ("search_path", scheme.as_str()),
                        ("statement_timeout", "5000"),
                    ]);
                Ok(PgPoolOptions::new()
                    .max_connections(8)
                    .acquire_timeout(Duration::from_secs(5))
                    .connect_lazy_with(opts))
            })
            .transpose()?;
        Ok(Some(Self {
            port,
            proof,
            proxy,
            users,
        }))
    }
    fn client_ip(&self, peer: SocketAddr, h: &HeaderMap) -> Api<IpAddr> {
        let xff = h.get("x-forwarded-for");
        if let Some(proxy) = self.proxy {
            if peer.ip() != proxy || h.get_all("x-forwarded-for").iter().count() != 1 {
                return Err(NETWORK);
            }
            // The configured ingress appends its observed socket client after all browser-supplied hops.
            xff.and_then(|v| v.to_str().ok())
                .and_then(|s| s.rsplit(',').next())
                .and_then(|s| s.trim().parse().ok())
                .ok_or(NETWORK)
        } else if xff.is_some()
            || h.contains_key("x-real-ip")
            || h.contains_key("forwarded")
            || h.contains_key("x-forwarded-proto")
        {
            Err(NETWORK)
        } else {
            Ok(peer.ip())
        }
    }
}
struct Failure(StatusCode, &'static str);
type Api<T> = std::result::Result<T, Failure>;
const NETWORK: Failure = Failure(StatusCode::FORBIDDEN, "ai_access_network_denied");
const UNAVAILABLE: Failure = Failure(
    StatusCode::SERVICE_UNAVAILABLE,
    "ai_access_dependency_unavailable",
);
const LOGIN: Failure = Failure(StatusCode::UNAUTHORIZED, "ai_access_login_required");
const OIDC: Failure = Failure(StatusCode::FORBIDDEN, "ai_access_oidc_required");
const QUERY: Failure = Failure(StatusCode::BAD_REQUEST, "ai_access_query_not_allowed");
impl IntoResponse for Failure {
    fn into_response(self) -> Response<Body> {
        (self.0, Json(json!({"detail":{"code":self.1}}))).into_response()
    }
}
fn private(mut resp: Response<Body>) -> Response<Body> {
    for (k, v) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
    ] {
        resp.headers_mut().insert(k, HeaderValue::from_static(v));
    }
    resp
}
pub(super) fn matches(path: &str) -> bool {
    path.starts_with("/api/company-ai/") || path.starts_with("/company-ai/")
}
async fn read_json(res: hyper::Response<hyper::body::Incoming>, max: usize) -> Api<Value> {
    let bytes = Limited::new(res.into_body(), max)
        .collect()
        .await
        .map_err(|_| UNAVAILABLE)?
        .to_bytes();
    serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)
}
fn attribute(h: &HeaderMap, name: &str) -> Api<Option<HeaderValue>> {
    if h.get_all(name).iter().count() > 1 {
        return Err(Failure(
            StatusCode::BAD_REQUEST,
            "ai_access_invalid_request",
        ));
    }
    Ok(h.get(name).cloned())
}
async fn principal(listener: &Listener, b: &Bridge, h: &HeaderMap) -> Api<(String, bool)> {
    let auth = attribute(h, "authorization")?;
    let cookie = attribute(h, "cookie")?;
    let device_auth = auth
        .as_ref()
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split_once(' '))
        .is_some_and(|(scheme, v)| scheme.eq_ignore_ascii_case("bearer") && v.starts_with("sk-"));
    let device_cookie = cookie
        .as_ref()
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| {
            s.split(';')
                .map(str::trim)
                .filter_map(|p| p.split_once('='))
                .any(|(n, v)| n == "token" && v.trim_matches('"').starts_with("sk-"))
        });
    if device_auth || device_cookie {
        return Err(Failure(
            StatusCode::UNAUTHORIZED,
            "ai_access_browser_login_required",
        ));
    }
    if auth.is_none() && cookie.is_none() {
        return Err(LOGIN);
    }
    let mut check = Request::builder().uri("/api/v1/auths/");
    if let Some(v) = auth {
        check = check.header("authorization", v);
    }
    if let Some(v) = cookie {
        check = check.header("cookie", v);
    }
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        listener.request(check.body(Body::empty()).unwrap()),
    )
    .await
    .map_err(|_| UNAVAILABLE)?
    .map_err(|_| UNAVAILABLE)?;
    if matches!(
        res.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ) {
        return Err(LOGIN);
    }
    if res.status() != StatusCode::OK {
        return Err(UNAVAILABLE);
    }
    let user = tokio::time::timeout(Duration::from_secs(5), read_json(res, 512 * 1024))
        .await
        .map_err(|_| UNAVAILABLE)??;
    let id = user["id"].as_str().filter(|s| !s.is_empty()).ok_or(LOGIN)?;
    let role = user["role"]
        .as_str()
        .filter(|s| matches!(*s, "user" | "admin"))
        .ok_or(OIDC)?;
    let sql = r#"SELECT u.oauth::jsonb #>> '{oidc,sub}' FROM "user" u WHERE u.id=$1 AND u.role=$2 AND (SELECT count(*) FROM "user" x WHERE x.oauth::jsonb #>> '{oidc,sub}'=u.oauth::jsonb #>> '{oidc,sub}')=1"#;
    let sub = sqlx::query_scalar::<_, Option<String>>(sql)
        .bind(id)
        .bind(role)
        .fetch_optional(b.users.as_ref().ok_or(UNAVAILABLE)?)
        .await
        .map_err(|_| UNAVAILABLE)?
        .flatten()
        .filter(|s| !s.trim().is_empty() && s.len() <= 128)
        .ok_or(OIDC)?;
    Ok((sub, role == "admin"))
}
async fn dispatch(
    listener: &Listener,
    peer: SocketAddr,
    req: Request,
    path: &str,
) -> Api<Response<Body>> {
    let b = listener.company_ai.as_ref().ok_or(Failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "ai_access_not_configured",
    ))?;
    let address = b.client_ip(peer, req.headers())?.to_string();
    let mut gateway = listener.clone();
    gateway.host = b.port;
    let call = |method: Method, target: &str| {
        Request::builder()
            .method(method)
            .uri(target)
            .header("x-company-ai-bridge", b.proof.clone())
            .header("x-company-ai-client-ip", &address)
    };
    let check = call(Method::GET, "/company-ai/network-access")
        .body(Body::empty())
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        let res = gateway.request(check).await.map_err(|_| UNAVAILABLE)?;
        if res.status() == StatusCode::FORBIDDEN {
            return Err(NETWORK);
        }
        if res.status() != StatusCode::OK || read_json(res, 1024).await? != json!({"allowed":true})
        {
            return Err(UNAVAILABLE);
        }
        Ok(())
    })
    .await
    .map_err(|_| UNAVAILABLE)??;
    let (parts, body) = req.into_parts();
    let method = parts.method;
    let h = &parts.headers;
    if h.contains_key(header::UPGRADE) {
        return Err(Failure(
            StatusCode::BAD_REQUEST,
            "ai_access_invalid_request",
        ));
    }
    if company_ai_assets::matches(path) {
        if !matches!(method, Method::GET | Method::HEAD) {
            return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
        }
        let req = Request::builder()
            .method(method)
            .uri(parts.uri)
            .body(Body::empty())
            .unwrap();
        let (mut parts, body) = req.into_parts();
        for name in [
            header::RANGE,
            header::IF_RANGE,
            header::IF_NONE_MATCH,
            header::IF_MODIFIED_SINCE,
        ] {
            if let Some(v) = h.get(&name) {
                parts.headers.insert(name, v.clone());
            }
        }
        return Ok(company_ai_assets::serve(Request::from_parts(parts, body), path, false).await);
    }
    let infer = path.starts_with("/company-ai/v1/");
    if !infer && !path.starts_with("/api/company-ai/") {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    if !matches!(method, Method::GET | Method::POST) {
        return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
    }
    let q = parts.uri.query().unwrap_or_default();
    if !(q.is_empty()
        || (method == Method::POST
            && matches!(
                path,
                "/company-ai/v1/messages" | "/company-ai/v1/messages/count_tokens"
            )
            && q == "beta=true"))
    {
        return Err(QUERY);
    }
    let native = matches!(
        path,
        "/api/company-ai/device/start"
            | "/api/company-ai/device/poll"
            | "/api/company-ai/device/ack"
    );
    // Forward the origin-form path only. Use its original escaping for safe non-ASCII and parameter values.
    let mut out = call(method.clone(), parts.uri.path());
    if !infer && !native {
        let (subject, admin) = principal(listener, b, h).await?;
        out = out
            .header(
                "x-company-ai-subject",
                HeaderValue::from_str(&subject).map_err(|_| OIDC)?,
            )
            .header("x-company-ai-admin", if admin { "1" } else { "0" });
    }
    for n in [
        "origin",
        "sec-fetch-site",
        "x-company-ai-action",
        "anthropic-version",
        "anthropic-beta",
    ] {
        if let Some(v) = attribute(h, n)? {
            out = out.header(n, v);
        }
    }
    if infer {
        for n in ["authorization", "x-api-key"] {
            if let Some(v) = attribute(h, n)? {
                out = out.header(n, v);
            }
        }
    }
    let chat = matches!(
        path,
        "/company-ai/v1/chat/completions" | "/company-ai/v1/antigravity/v1/chat/completions"
    );
    if chat {
        for n in ["user-agent", "x-goog-api-client"] {
            if let Some(v) =
                attribute(h, n)?.filter(|v| v.to_str().is_ok_and(|s| chat_attribution_header(n, s)))
            {
                out = out.header(n, v);
            }
        }
    }
    let data = if method == Method::POST {
        let raw = to_bytes(body, if infer { 8 << 20 } else { 16000 })
            .await
            .map_err(|_| Failure(StatusCode::PAYLOAD_TOO_LARGE, "ai_access_request_too_large"))?;
        out = out.header(header::CONTENT_TYPE, "application/json");
        if raw.is_empty() && (!infer || path.starts_with("/company-ai/v1/antigravity/v1beta:")) {
            Body::from("{}")
        } else {
            if !serde_json::from_slice::<Value>(&raw).is_ok_and(|v| v.is_object()) {
                return Err(Failure(StatusCode::BAD_REQUEST, "ai_access_invalid_json"));
            }
            Body::from(raw)
        }
    } else {
        Body::empty()
    };
    let timeout = if chat { 3600 } else { 600 };
    let res = tokio::time::timeout(
        Duration::from_secs(timeout),
        gateway.request(out.body(data).map_err(|_| UNAVAILABLE)?),
    )
    .await
    .map_err(|_| UNAVAILABLE)?
    .map_err(|_| UNAVAILABLE)?;
    let mut out = Response::builder()
        .status(res.status())
        .header("x-accel-buffering", "no");
    for n in [header::CONTENT_TYPE, header::RETRY_AFTER] {
        if let Some(v) = res.headers().get(&n) {
            out = out.header(n, v);
        }
    }
    let data = res.into_body().into_data_stream();
    let stream = futures::stream::try_unfold(data, move |mut data| async move {
        let chunk = tokio::time::timeout(Duration::from_secs(timeout), data.next())
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "upstream read timed out")
            })?;
        match chunk {
            None => Ok(None),
            Some(Ok(bytes)) => Ok(Some((bytes, data))),
            Some(Err(_)) => Err(std::io::Error::other(
                "upstream closed before the response completed",
            )),
        }
    });
    out.body(Body::from_stream(stream)).map_err(|_| UNAVAILABLE)
}
pub(super) async fn serve(
    listener: &Listener,
    peer: SocketAddr,
    req: Request,
    path: &str,
) -> Response<Body> {
    private(
        dispatch(listener, peer, req, path)
            .await
            .unwrap_or_else(IntoResponse::into_response),
    )
}
