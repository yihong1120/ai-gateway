use super::*;
use crate::settings::opt;
use axum::http::StatusCode;
use axum::{
    body::Body,
    extract::{Path, Request},
    http::Method,
};
use url::Url;

fn upstream_base(service: &str) -> Result<Url, Error> {
    let (key, default) = match service {
        "chat" => ("BFF_CHAT_API_URL", "http://127.0.0.1:8001"),
        "ai_usage" => ("BFF_AI_USAGE_API_URL", "http://127.0.0.1:8012"),
        "ai_access" => ("BFF_AI_ACCESS_API_URL", "http://127.0.0.1:8013"),
        "db_management" => ("BFF_MANAGEMENT_API_URL", "http://127.0.0.1:8005"),
        "detection" => ("BFF_DETECTION_API_URL", "http://127.0.0.1:8000"),
        "fcm" => ("BFF_FCM_API_URL", "http://127.0.0.1:8003"),
        "files" | "file_manage" => ("BFF_FILES_API_URL", "http://127.0.0.1:8004"),
        "streaming" | "streaming_web" => ("BFF_STREAMING_API_URL", "http://127.0.0.1:8800"),
        "violations" => ("BFF_VIOLATIONS_API_URL", "http://127.0.0.1:8002"),
        _ => return Err(err(404, json!("bff_route_not_allowed"))),
    };
    let url = Url::parse(&opt(key, default)).map_err(|_| internal())?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(internal());
    }
    Ok(url)
}

fn target(base: &Url, path: &str, query: Option<&str>) -> Result<Url, Error> {
    if path.split('/').any(|s| {
        matches!(s, "." | ".." | "internal")
            || s.contains(['%', '\\'])
            || s.chars().any(char::is_control)
    }) {
        return Err(err(404, json!("bff_route_not_allowed")));
    }
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| internal())?
        .pop_if_empty()
        .extend(path.split('/'));
    url.set_query(query);
    Ok(url)
}

fn request_headers(
    h: &HeaderMap,
    token: &str,
    base: &str,
    name: &str,
    peer: SocketAddr,
) -> Result<HeaderMap, Error> {
    let mut out = HeaderMap::new();
    for (k, v) in h {
        let field = k.as_str();
        if field.starts_with("x-company-ai-")
            || field.starts_with("x-forwarded-")
            || matches!(
                field,
                "authorization"
                    | "connection"
                    | "content-length"
                    | "cookie"
                    | "x-real-ip"
                    | "host"
                    | "proxy-authorization"
                    | "te"
                    | "trailer"
                    | "transfer-encoding"
                    | "upgrade"
                    | "x-csrf-token"
                    | "x-bff-request"
                    | "forwarded"
                    | "proxy-connection"
            )
        {
            continue;
        }
        if h.get_all("connection")
            .iter()
            .filter_map(|c| c.to_str().ok())
            .flat_map(|c| c.split(','))
            .any(|s| s.trim().eq_ignore_ascii_case(field))
        {
            continue;
        }
        out.append(k, v.clone());
    }
    let u = Url::parse(base).map_err(|_| internal())?;
    let host = HeaderValue::from_str(u.authority()).map_err(|_| internal())?;
    out.insert("host", host.clone());
    out.insert("x-forwarded-host", host);
    out.insert("x-forwarded-proto", HeaderValue::from_static("https"));
    out.insert("x-bff-request", HeaderValue::from_static("1"));
    out.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| internal())?,
    );
    if name == "ai_access" {
        let proof = opt("BFF_COMPANY_AI_NETWORK_PROXY_KEY", "");
        if proof.len() < 32 {
            return Err(err(503, json!("company_ai_network_proxy_not_configured")));
        }
        out.insert(
            "x-company-ai-network-proxy",
            HeaderValue::from_str(&proof).map_err(|_| internal())?,
        );
        out.insert(
            "x-company-ai-client-ip",
            HeaderValue::from_str(
                &crate::client_ip(h, peer)
                    .ok_or_else(|| err(403, json!("company_ai_client_ip_required")))?
                    .to_string(),
            )
            .map_err(|_| internal())?,
        );
    }
    Ok(out)
}
pub async fn forward(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((service, path)): Path<(String, String)>,
    req: Request,
) -> Result<Response, Error> {
    forward_path(app, peer, service, path, req).await
}
pub async fn forward_root(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(service): Path<String>,
    req: Request,
) -> Result<Response, Error> {
    forward_path(app, peer, service, String::new(), req).await
}
async fn forward_path(
    app: App,
    peer: SocketAddr,
    service: String,
    path: String,
    req: Request,
) -> Result<Response, Error> {
    let (parts, body) = req.into_parts();
    let upstream_base = upstream_base(&service)?;
    let url = target(&upstream_base, &path, parts.uri.query())?;
    let (mut conn, mut s, _, base) = current(&app, &parts.headers, peer).await?;
    if !matches!(parts.method, Method::GET | Method::HEAD | Method::OPTIONS) {
        browser::check_csrf(&app, &parts.headers, &s)?
    }
    let body = super::replay_body::ReplayBody::read(body).await?;
    let send = |session: &Session| {
        let access = access_token(&app, session)?;
        let req = app
            .proxy_http
            .request(parts.method.clone(), url.clone())
            .headers(request_headers(
                &parts.headers,
                &access,
                &base,
                &service,
                peer,
            )?);
        let req = body.attach(req)?;
        let sse = parts.method == Method::GET
            && (path.starts_with("metadata/stream-id/")
                || parts
                    .headers
                    .get("accept")
                    .and_then(|h| h.to_str().ok())
                    .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream")));
        Ok::<_, Error>(if sse {
            req
        } else {
            req.timeout(app.settings.proxy_timeout)
        })
    };
    let failed = || err(502, json!("bff_upstream_unavailable"));
    live(&app, &mut conn, &mut s, &base, false).await?;
    let mut upstream = send(&s)?.send().await.map_err(|_| failed())?;
    if upstream.status() == StatusCode::UNAUTHORIZED {
        live(&app, &mut conn, &mut s, &base, true).await?;
        upstream = send(&s)?.send().await.map_err(|_| failed())?;
    }
    let status = upstream.status();
    let mut resp = Response::builder().status(status);
    let mime = upstream
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let transform = mime
        .split(';')
        .next()
        .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
        && (service == "violations"
            || ((service == "files" || service == "file_manage")
                && status == StatusCode::OK
                && super::links::download_route(&path)));
    if mime.contains("text/event-stream") {
        resp = resp.header("x-accel-buffering", "no")
    }
    for (k, v) in upstream.headers() {
        if matches!(
            k.as_str(),
            "accept-ranges"
                | "content-disposition"
                | "content-language"
                | "content-range"
                | "content-type"
                | "etag"
                | "last-modified"
                | "retry-after"
                | "content-encoding"
        ) {
            resp = resp.header(k, v)
        }
    }
    let cookie = roll(&app, &mut conn, &s, Value::Null).await?;
    resp = resp.header("set-cookie", &cookie.headers()["set-cookie"]);
    let body = if transform {
        let raw = upstream.bytes().await.map_err(|_| failed())?;
        let api = Url::parse(&base).map_err(|_| internal())?;
        if let Ok(mut data) = serde_json::from_slice::<Value>(&raw) {
            if super::links::Links::new(&api, &upstream_base, &service).apply(&mut data) {
                if let Some(h) = resp.headers_mut() {
                    h.remove("etag");
                }
                Body::from(data.to_string())
            } else {
                Body::from(raw)
            }
        } else {
            Body::from(raw)
        }
    } else {
        Body::from_stream(upstream.bytes_stream())
    };
    resp.body(body).map_err(|_| internal())
}
