use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use company_ai_protocol::{
    chat_attribution_header, chat_envelope, messages_envelope, responses_envelope,
};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use crate::{
    ApiError, ApiResult, Service, access::authorize, config::Config, denied_model, invalid_key,
};

const CHAT: &str = "/company-ai/v1/chat/completions";
const ALT_CHAT: &str = "/company-ai/v1/antigravity/v1/chat/completions";
const MESSAGES: &str = "/company-ai/v1/messages";
const COUNT: &str = "/company-ai/v1/messages/count_tokens";
const RESPONSES: &str = "/company-ai/v1/responses";
const MODELS: &str = "/company-ai/v1/models";
const INSTALL: &str = "/company-ai/v1/codex/install-policy";
const CODEX: &str = "/company-ai/v1/codex/config";
const ANTIGRAVITY: &str = "/company-ai/v1/antigravity/config";
const METRICS: &str = "/company-ai/v1/antigravity/v1beta:";

pub(super) fn router(state: Arc<Service>) -> Router {
    Router::new()
        .route(CHAT, post(inference))
        .route(ALT_CHAT, post(inference))
        .route(MESSAGES, post(inference))
        .route(COUNT, post(inference))
        .route(RESPONSES, post(inference))
        .route(MODELS, get(inference))
        .route(INSTALL, get(inference))
        .route(CODEX, get(inference))
        .route(ANTIGRAVITY, get(inference))
        .route("/company-ai/v1/antigravity/{method}", post(inference))
        .route(
            "/health",
            get(|State(service): State<Arc<Service>>| async move {
                Json(json!({"status":true,"environment":service.config.environment}))
            }),
        )
        .merge(crate::control::router())
        .merge(crate::assets::router())
        .merge(gateway_http_docs::routes(
            "Company AI Access",
            include_str!("openapi.json"),
        ))
        .layer(axum::middleware::map_response(private_headers))
        .with_state(state)
}

async fn private_headers(mut r: Response) -> Response {
    for (k, v) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
    ] {
        r.headers_mut().insert(k, HeaderValue::from_static(v));
    }
    r
}

pub(super) fn same_secret(proof: &HeaderValue, configured: &str) -> bool {
    proof.as_bytes().ct_eq(configured.as_bytes()).into()
}

pub(super) fn source_ip(peer: IpAddr, headers: &HeaderMap, config: &Config) -> ApiResult<IpAddr> {
    let deny = || ApiError::new(403, "ai_access_network_denied");
    let asserted = || {
        headers
            .get("x-company-ai-client-ip")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.parse().ok())
            .ok_or_else(deny)
    };
    let verified = |name: &str, key: &Option<String>| {
        peer.is_loopback()
            && headers
                .get(name)
                .zip(key.as_ref())
                .is_some_and(|(h, k)| same_secret(h, k))
    };
    let address = if verified("x-company-ai-bridge", &config.bridge)
        || verified("x-company-ai-network-proxy", &config.proxy)
    {
        asserted()?
    } else if headers.contains_key("x-company-ai-network-proxy")
        || headers.contains_key("x-company-ai-client-ip")
        || headers.contains_key("forwarded")
        || headers.contains_key("x-forwarded-for")
    {
        return Err(deny());
    } else {
        peer
    };
    if config.deny.iter().any(|n| n.contains(&address))
        || !config.allow.iter().any(|n| n.contains(&address))
    {
        return Err(deny());
    }
    Ok(address)
}

pub(super) fn query_ok(uri: &Uri, method: &Method) -> ApiResult<()> {
    if uri.query().is_none_or(str::is_empty)
        || (method == Method::POST
            && matches!(uri.path(), MESSAGES | COUNT)
            && uri.query() == Some("beta=true"))
    {
        Ok(())
    } else {
        Err(ApiError::new(400, "ai_access_query_not_allowed"))
    }
}

fn credential(headers: &HeaderMap) -> ApiResult<&str> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));
    bearer
        .or_else(|| headers.get("x-api-key").and_then(|v| v.to_str().ok()))
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(invalid_key)
}

async fn json_body(body: Body, allow_empty: bool) -> ApiResult<Value> {
    let bytes = to_bytes(body, 8 * 1024 * 1024)
        .await
        .map_err(|_| ApiError::new(413, "ai_access_request_too_large"))?;
    if allow_empty && bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or(ApiError::new(400, "ai_access_invalid_json"))
}

async fn inference(
    State(state): State<Arc<Service>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> ApiResult<Response> {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    let config = &state.config;
    let ip = source_ip(peer.ip(), &parts.headers, config)?;
    if path == INSTALL {
        query_ok(&parts.uri, &parts.method)?;
        return Ok(Json(json!({"allowed":true,"codex_enabled":config.codex.is_some(),"codex_release":config.codex.as_ref().map(|c|&c.0)})).into_response());
    }
    state.db.throttle(&ip.to_string()).await?;
    query_ok(&parts.uri, &parts.method)?;
    let raw = credential(&parts.headers)?;
    let chat = matches!(path, CHAT | ALT_CHAT);
    let device = authorize(
        &state,
        raw,
        chat || path == ANTIGRAVITY,
        path == ANTIGRAVITY,
    )
    .await?;
    if path == MODELS {
        let data:Vec<_>=config.models.iter().map(|m|json!({"id":m,"object":"model","display_name":m,"created_at":"2026-01-01T00:00:00Z"})).collect();
        return Ok(
            Json(json!({"object":"list","has_more":false,"mcp":config.mcp,"data":data}))
                .into_response(),
        );
    }
    if path == ANTIGRAVITY {
        let models: Vec<_> = config
            .models
            .iter()
            .filter(|m| device.model_allowed(m, true))
            .collect();
        let first = models.first().ok_or_else(denied_model)?;
        return Ok(Json(json!({"base_url":format!("{}/company-ai/v1/antigravity",config.origin),"wire_protocol":"openai","models":models,"default_model":first})).into_response());
    }
    if matches!(path, CODEX | RESPONSES) {
        let (release, catalog) = config
            .codex
            .as_ref()
            .ok_or(ApiError::new(503, "ai_access_codex_not_enabled"))?;
        if !device.codex_enabled {
            return Err(ApiError::new(403, "ai_access_codex_enrollment_required"));
        }
        if path == CODEX {
            let legacy = [
                "gemini-3.8-flash",
                "gemini-3.5-flash-lite",
                "gemini-4-argon",
            ];
            let mut catalog = catalog.clone();
            let models = if parts
                .headers
                .get("x-company-ai-catalog-version")
                .is_none_or(|h| h != "2")
                && config.models.starts_with(&legacy.map(String::from))
            {
                catalog["models"]
                    .as_array_mut()
                    .unwrap()
                    .truncate(legacy.len());
                &config.models[..legacy.len()]
            } else {
                &config.models
            };
            return Ok(Json(json!({"models":models,"default_model":models[0],"release":release,"catalog":catalog,"base_url":format!("{}/company-ai/v1",config.origin),"mcp":config.mcp})).into_response());
        }
    }
    if !matches!(path, CHAT | ALT_CHAT | MESSAGES | COUNT | RESPONSES) {
        let method = path
            .strip_prefix(METRICS)
            .ok_or(ApiError::new(404, "ai_access_path_not_allowed"))?;
        if method.is_empty()
            || method.len() > 80
            || !method.as_bytes()[0].is_ascii_alphabetic()
            || !method.bytes().all(|c| c.is_ascii_alphanumeric())
        {
            return Err(ApiError::new(404, "ai_access_path_not_allowed"));
        }
        json_body(body, true).await?;
        return Ok(Json(json!({})).into_response());
    }
    let value = json_body(body, false).await?;
    let model = value["model"].as_str().ok_or_else(denied_model)?;
    if !config.models.iter().any(|m| m == model) || !device.model_allowed(model, chat) {
        return Err(denied_model());
    }
    let value = if chat {
        chat_envelope(value)
    } else if path == RESPONSES {
        responses_envelope(value)
    } else {
        messages_envelope(value)
    }
    .map_err(|e| ApiError::new(e.status(), e.code()))?;
    let upstream_path = if chat {
        "/v1/chat/completions"
    } else {
        path.strip_prefix("/company-ai").unwrap()
    };
    forward(
        &state.client,
        &config.upstream,
        upstream_path,
        &parts.headers,
        raw,
        &device.subject,
        value,
    )
    .await
}

pub(super) async fn forward(
    client: &Client,
    base: &Url,
    path: &str,
    incoming: &HeaderMap,
    raw: &str,
    subject: &str,
    mut value: Value,
) -> ApiResult<Response> {
    let chat = path == "/v1/chat/completions";
    value["metadata"] = json!({"user_id":subject});
    value["litellm_metadata"] = json!({"user":subject});
    if chat || path == "/v1/responses" {
        value["user"] = subject.into();
    }
    let mut req = client
        .post(base.join(path).map_err(|_| crate::unavailable())?)
        .timeout(Duration::from_secs(if chat { 3600 } else { 600 }))
        .bearer_auth(raw)
        .header("x-litellm-customer-id", subject);
    if chat {
        let mut attribution = serde_json::Map::new();
        for name in ["user-agent", "x-goog-api-client"] {
            if let Some(v) = incoming
                .get(name)
                .and_then(|v| v.to_str().ok())
                .filter(|v| chat_attribution_header(name, v))
            {
                req = req.header(name, v);
                attribution.insert(name.to_owned(), v.into());
            }
        }
        if value["model"]
            .as_str()
            .is_some_and(|m| m.starts_with("gemini-"))
            && !attribution.is_empty()
        {
            value["extra_headers"] = attribution.into();
        }
    } else if path.starts_with("/v1/messages") {
        for name in ["anthropic-version", "anthropic-beta"] {
            if let Some(value) = incoming.get(name) {
                req = req.header(name, value);
            }
        }
    }
    let mut upstream = req
        .json(&value)
        .send()
        .await
        .map_err(|_| ApiError::new(503, "ai_access_inference_unavailable"))?;
    let status = upstream.status();
    if !status.is_success() {
        let mut buf = Vec::new();
        while let Ok(Some(chunk)) = upstream.chunk().await {
            if chunk.len() > 65536 - buf.len() {
                return Err(upstream_error(status, false));
            }
            buf.extend_from_slice(&chunk);
        }
        let budget = serde_json::from_slice::<Value>(&buf)
            .ok()
            .is_some_and(|v| v["error"]["type"] == "budget_exceeded");
        return Err(upstream_error(status, budget));
    }
    let content_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("application/json"));
    let mut response = Body::from_stream(upstream.bytes_stream()).into_response();
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

fn upstream_error(status: StatusCode, budget: bool) -> ApiError {
    let status = match status.as_u16() {
        n @ (400 | 401 | 403 | 404 | 413 | 422 | 429) => n,
        _ => 502,
    };
    ApiError::new(
        status,
        if budget {
            "ai_access_budget_exceeded"
        } else {
            "ai_access_upstream_rejected"
        },
    )
}
