use std::{
    net::SocketAddr, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc, time::Duration,
};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{ConnectInfo, Path, Request, State},
    http::{HeaderMap, Method},
    routing::{get, post},
};
use fernet::Fernet;
use gateway_oidc::Verifier;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::{
    ApiError, ApiResult, Service,
    config::Config,
    gateway::{same_secret, source_ip},
    storage::{Registry, digest},
};

mod devices;
mod enrollment;
mod maintenance;
mod records;

const PREFIX: &str = "/api/company-ai";

pub(super) struct Control {
    cipher: Fernet,
    oidc: Option<Verifier>,
    // Serializes control mutations while committed checkpoints survive failed upstream calls.
    changes: Mutex<()>,
}
impl Control {
    pub async fn load(cfg: &Config, db: &Registry) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = PathBuf::from(std::env::var("AI_ACCESS_STATE_DIR")?);
        let file = dir.join("access.key");
        let directory = std::fs::symlink_metadata(&dir)?;
        let metadata = std::fs::symlink_metadata(&file)?;
        if !dir.is_absolute()
            || !directory.is_dir()
            || !metadata.is_file()
            || directory.permissions().mode() & 0o077 != 0
            || metadata.permissions().mode() & 0o077 != 0
            || metadata.len() != 44
        {
            return Err("registry directory and access.key must be private regular entries".into());
        }
        let key = std::fs::read_to_string(file)?;
        let fingerprint: String =
            sqlx::query_scalar("SELECT key_hash FROM registry_metadata WHERE id=1")
                .fetch_one(&db.pool)
                .await?;
        if digest(&key) != fingerprint {
            return Err("access.key does not match registry fingerprint".into());
        }
        let cipher = Fernet::new(&key).ok_or("invalid registry key")?;
        let oidc = cfg
            .audience
            .as_ref()
            .map(|aud| {
                Verifier::new(
                    cfg.issuer.as_str(),
                    &format!(
                        "{}/protocol/openid-connect/certs",
                        cfg.issuer.as_str().trim_end_matches('/')
                    ),
                    aud,
                    "RS256",
                    Duration::from_secs(300),
                    Duration::from_secs(5),
                )
            })
            .transpose()
            .map_err(|_| "invalid OIDC verifier configuration")?;
        if oidc.is_none() && cfg.bridge.as_ref().is_none_or(|key| key.len() < 32) {
            return Err("control requires a pinned OIDC audience or a private bridge".into());
        }
        Ok(Self {
            cipher,
            oidc,
            changes: Default::default(),
        })
    }
    #[cfg(test)]
    pub fn fixture() -> Self {
        Self {
            cipher: Fernet::new(&Fernet::generate_key()).unwrap(),
            oidc: None,
            changes: Default::default(),
        }
    }
}
pub(super) fn router() -> Router<Arc<Service>> {
    Router::new().nest(
        PREFIX,
        Router::new()
            .route("/policy", get(browser))
            .route("/devices", get(browser))
            .route("/admin/devices", get(browser))
            .route("/devices/{id}/revoke", post(browser))
            .route("/admin/devices/{id}/revoke", post(browser))
            .route("/enrollments/{id}", get(browser))
            .route("/enrollments/{id}/approve", post(browser))
            .route("/device/start", post(native))
            .route("/device/poll", post(native))
            .route("/device/ack", post(native)),
    )
}
fn login() -> ApiError {
    ApiError::new(401, "ai_access_login_required")
}
fn str_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}
async fn principal(
    state: &Service,
    peer: SocketAddr,
    headers: &HeaderMap,
    admin: bool,
) -> ApiResult<String> {
    let bridge = peer.ip().is_loopback()
        && headers
            .get("x-company-ai-bridge")
            .zip(state.config.bridge.as_ref())
            .is_some_and(|(v, key)| same_secret(v, key));
    let (subject, assert_admin) = if bridge {
        (
            str_header(headers, "x-company-ai-subject")
                .ok_or_else(login)?
                .to_owned(),
            str_header(headers, "x-company-ai-admin") == Some("1"),
        )
    } else {
        let raw = str_header(headers, "authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or_else(login)?;
        let claims = state
            .control
            .oidc
            .as_ref()
            .ok_or_else(login)?
            .verify(raw)
            .await
            .map_err(|_| login())?;
        (claims["sub"].as_str().ok_or_else(login)?.to_owned(), true)
    };
    if subject.is_empty() || subject.chars().count() > 128 {
        return Err(login());
    }
    check_member(state, &subject, false).await?;
    if admin && (!assert_admin || !state.directory.allowed(state, &subject, true, true).await?) {
        return Err(ApiError::new(403, "ai_access_admin_required"));
    }
    Ok(subject)
}
async fn check_member(state: &Service, sub: &str, fresh: bool) -> ApiResult<()> {
    if state.directory.allowed(state, sub, fresh, false).await? {
        return Ok(());
    }
    state.db.revoke_membership(sub).await?;
    Err(ApiError::new(403, "ai_access_not_authorized"))
}
fn csrf(cfg: &Config, h: &HeaderMap) -> ApiResult<()> {
    let origin = str_header(h, "origin").unwrap_or("");
    if (origin != cfg.origin && !cfg.control_origins.iter().any(|o| o == origin))
        || str_header(h, "x-company-ai-action") != Some("1")
        || !matches!(str_header(h, "sec-fetch-site"), None | Some("same-origin"))
    {
        return Err(ApiError::new(403, "ai_access_same_origin_required"));
    }
    Ok(())
}
async fn form<T: DeserializeOwned>(req: Request) -> ApiResult<T> {
    let bytes = to_bytes(req.into_body(), 16000)
        .await
        .map_err(|_| ApiError::new(413, "ai_access_request_too_large"))?;
    serde_json::from_slice(&bytes).map_err(|_| invalid_form())
}
fn invalid_form() -> ApiError {
    ApiError::new(422, "ai_access_invalid_request")
}
fn policy(c: &Config) -> Value {
    json!({"environment":c.environment,"portal_origin":c.origin,"inference_base_url":format!("{}/company-ai",c.origin),"models":c.models,"default_model":c.models[0],"codex_enabled":c.codex.is_some(),"antigravity_enabled":true,
        "codex_models":if c.codex.is_some(){c.models.as_slice()}else{&[]},"codex_release":c.codex.as_ref().map(|v|&v.0),"lease_seconds":30*86400,"confirmation_seconds":90*86400,
        "max_devices":3,"inference_network_configured":!c.allow.is_empty(),"windows_setup_url":format!("{}/company-ai/downloads/Setup-CompanyAI.ps1",c.origin),"product_name":"changdar-ai","windows_installer_url":format!("{}/company-ai/downloads/changdar-ai-setup.exe",c.origin),"mcp":c.mcp})
}
async fn browser(
    State(state): State<Arc<Service>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    params: Option<Path<String>>,
    req: Request,
) -> ApiResult<Json<Value>> {
    source_ip(peer.ip(), req.headers(), &state.config)?;
    let trusted_bridge = req
        .headers()
        .get("x-company-ai-bridge")
        .zip(state.config.bridge.as_ref())
        .is_some_and(|(proof, key)| same_secret(proof, key));
    if req.headers().contains_key("authorization")
        && state.config.proxy.is_some()
        && peer.ip().is_loopback()
        && !req.headers().contains_key("x-company-ai-network-proxy")
        && !trusted_bridge
    {
        return Err(ApiError::new(403, "ai_access_network_denied"));
    }
    if req.method() == Method::POST {
        csrf(&state.config, req.headers())?;
    }
    let path = req.uri().path().to_owned();
    let admin = path.starts_with("/admin/") || path.starts_with("/api/company-ai/admin/");
    let subject = principal(&state, peer, req.headers(), admin).await?;
    let id = params.map(|Path(id)| id).unwrap_or_default();
    let value = if path.ends_with("/policy") {
        policy(&state.config)
    } else if path.ends_with("/devices") {
        devices::list(&state, if admin { None } else { Some(&subject) }).await?
    } else if path.ends_with("/revoke") {
        let _guard = state.control.changes.lock().await;
        devices::revoke(&state, &id, &subject, admin).await?
    } else if path.ends_with("/approve") {
        let body = form(req).await?;
        let _guard = state.control.changes.lock().await;
        enrollment::approve(&state, &id, &subject, body).await?
    } else {
        enrollment::preview(&state, &id, &subject).await?
    };
    Ok(Json(value))
}
async fn native(
    State(state): State<Arc<Service>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> ApiResult<Json<Value>> {
    let address = source_ip(peer.ip(), req.headers(), &state.config)?.to_string();
    let path = req.uri().path().to_owned();
    let value = if path.ends_with("/start") {
        if req.headers().contains_key("origin") {
            return Err(ApiError::new(403, "ai_access_native_client_required"));
        }
        enrollment::start(&state, form(req).await?, &address).await?
    } else {
        if path.ends_with("/poll") {
            state.db.limit("proof", &address, 100, 60).await?;
        }
        let form: enrollment::Proof = form(req).await?;
        let _guard = state.control.changes.lock().await;
        if path.ends_with("/poll") {
            enrollment::poll(&state, form).await?
        } else {
            enrollment::ack(&state, form).await?
        }
    };
    Ok(Json(value))
}
pub(super) async fn maintain(service: Arc<Service>) {
    loop {
        maintenance::cycle(&service)
            .await
            .unwrap_or_else(|_| eprintln!("company AI registry maintenance deferred"));
        tokio::time::sleep(Duration::from_secs(300)).await;
    }
}
