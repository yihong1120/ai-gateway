use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use chrono::{DateTime, NaiveDateTime, Utc};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::{
    ApiError, ApiResult, Service, denied_model, invalid_key,
    storage::{Device, digest},
    unavailable,
};

#[derive(Default)]
pub(super) struct Directory {
    token: Mutex<Option<(String, Instant)>>,
    members: Mutex<HashMap<String, (bool, Instant)>>,
}

pub(super) fn endpoint(base: &Url, segments: &[&str]) -> ApiResult<Url> {
    let mut url = base.clone();
    let mut path = url.path_segments_mut().map_err(|_| unavailable())?;
    path.pop_if_empty();
    for segment in segments {
        if segment.is_empty() || matches!(*segment, "." | "..") {
            return Err(unavailable());
        }
        path.push(segment);
    }
    drop(path);
    Ok(url)
}

#[derive(Deserialize)]
struct DirectoryToken {
    access_token: String,
    expires_in: u64,
}

impl Directory {
    async fn token(&self, state: &Service) -> ApiResult<String> {
        let mut slot = self.token.lock().await;
        if let Some((token, until)) = &*slot
            && *until > Instant::now()
        {
            return Ok(token.clone());
        }
        let config = &state.config;
        let token: DirectoryToken = state
            .client
            .post(endpoint(
                &config.issuer,
                &["protocol", "openid-connect", "token"],
            )?)
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", &config.directory_client),
                ("client_secret", &config.directory_secret),
            ])
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|_| unavailable())?
            .error_for_status()
            .map_err(|_| unavailable())?
            .json()
            .await
            .map_err(|_| unavailable())?;
        if token.access_token.is_empty() {
            return Err(unavailable());
        }
        *slot = Some((
            token.access_token.clone(),
            Instant::now() + Duration::from_secs(token.expires_in.saturating_sub(30).min(86400)),
        ));
        Ok(token.access_token)
    }

    pub(super) async fn allowed(
        &self,
        state: &Service,
        subject: &str,
        fresh: bool,
        admin: bool,
    ) -> ApiResult<bool> {
        if let Some((allowed, until)) = self.members.lock().await.get(subject)
            && *until > Instant::now()
            && !fresh
            && !admin
        {
            return Ok(*allowed);
        }
        let token = self.token(state).await?;
        let config = &state.config;
        let (base, realm) = config
            .issuer
            .as_str()
            .rsplit_once("/realms/")
            .ok_or_else(unavailable)?;
        let user = endpoint(
            &Url::parse(base).map_err(|_| unavailable())?,
            &["admin", "realms", realm, "users", subject],
        )?;
        let response = directory_get(&state.client, user.clone(), &token).await?;
        let allowed = if response.status() == 404 {
            false
        } else {
            if response.status() == 401 {
                *self.token.lock().await = None;
            }
            if response.status() != 200 {
                return Err(unavailable());
            }
            let info: Value = response.json().await.map_err(|_| unavailable())?;
            if info["id"] != subject || info["enabled"] != true {
                false
            } else {
                let roles = endpoint(
                    &user,
                    &["role-mappings", "clients", &config.role_client, "composite"],
                )?;
                let response = directory_get(&state.client, roles, &token).await?;
                if response.status() != 200 {
                    return Err(unavailable());
                }
                #[derive(Deserialize)]
                struct Role {
                    name: String,
                }
                let roles: Vec<Role> = response.json().await.map_err(|_| unavailable())?;
                roles.iter().any(|r| config.roles.contains(&r.name))
                    && (!admin || roles.iter().any(|r| config.admin_roles.contains(&r.name)))
            }
        };
        if admin {
            return Ok(allowed);
        }
        let mut cache = self.members.lock().await;
        if cache.len() >= 4096 {
            cache.retain(|_, (_, end)| *end > Instant::now());
        }
        if cache.len() < 4096 {
            cache.insert(
                subject.into(),
                (allowed, Instant::now() + Duration::from_secs(30)),
            );
        }
        Ok(allowed)
    }
}

async fn directory_get(client: &Client, url: Url, token: &str) -> ApiResult<reqwest::Response> {
    client
        .get(url)
        .bearer_auth(token)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| unavailable())
}

pub(super) async fn authorize(
    state: &Service,
    raw: &str,
    chat: bool,
    refresh: bool,
) -> ApiResult<Device> {
    let hash = digest(raw);
    let device = state.db.by_key(&hash).await?;
    if !state
        .directory
        .allowed(state, &device.subject, false, false)
        .await?
    {
        state.db.revoke_membership(&device.subject).await?;
        return Err(ApiError::new(403, "ai_access_not_authorized"));
    }
    let models = if chat && (refresh || device.antigravity_models.is_none()) {
        Some(grants(state, raw, &hash, &device).await?)
    } else {
        None
    };
    state.db.touch(&hash, models.as_ref()).await
}

impl Device {
    pub(super) fn model_allowed(&self, model: &str, chat: bool) -> bool {
        !chat
            || self
                .antigravity_models
                .as_ref()
                .is_some_and(|list| list.iter().any(|m| m == model))
    }
}

pub(super) async fn key_info(
    state: &Service,
    hash: &str,
    id: &str,
    subject: &str,
) -> ApiResult<Option<KeyInfo>> {
    let config = &state.config;
    let response = state
        .client
        .get(endpoint(&config.upstream, &["key", "info"])?)
        .query(&[("key", hash)])
        .bearer_auth(&config.master_key)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|_| unavailable())?;
    if response.status() == 404 {
        return Ok(None);
    }
    let status = response.status();
    let payload: Value = response.json().await.map_err(|_| unavailable())?;
    if matches!(status.as_u16(), 400 | 401)
        && (payload["error"]["type"] == "not_found_error"
            || payload["error"]["message"] == "Key not found in database")
    {
        return Ok(None);
    }
    if status != 200 {
        return Err(unavailable());
    }
    let info: KeyInfo =
        serde_json::from_value(payload["info"].clone()).map_err(|_| unavailable())?;
    if info.key_alias != format!("company-ai-{}-{}", config.environment, id)
        || info.metadata["company_ai_subject"] != subject
        || info.metadata["company_ai_device"] != id
        || info.metadata["company_ai_environment"] != config.environment
    {
        return Err(unavailable());
    }
    if info.blocked == Some(true)
        || info.deleted_at.is_some()
        || matches!(
            info.status.as_deref(),
            Some("expired" | "revoked" | "deleted" | "blocked")
        )
    {
        return Err(invalid_key());
    }
    if !matches!(info.status.as_deref(), None | Some("active")) {
        return Err(unavailable());
    }
    if let Some(expires) = &info.expires {
        let time = DateTime::parse_from_rfc3339(expires)
            .map(|dt| dt.to_utc())
            .or_else(|_| {
                NaiveDateTime::parse_from_str(expires, "%Y-%m-%dT%H:%M:%S%.f")
                    .map(|dt| dt.and_utc())
            })
            .map_err(|_| unavailable())?;
        if time <= Utc::now() {
            return Err(invalid_key());
        }
    }
    Ok(Some(info))
}

async fn grants(state: &Service, raw: &str, hash: &str, device: &Device) -> ApiResult<Vec<String>> {
    let config = &state.config;
    let info = key_info(state, hash, &device.id, &device.subject)
        .await?
        .ok_or_else(invalid_key)?;
    let models: Vec<_> = config
        .models
        .iter()
        .filter(|m| info.models.contains(m))
        .cloned()
        .collect();
    if models.is_empty() {
        return Err(denied_model());
    }
    let mut routes = info.allowed_routes;
    let old = ["/v1/messages", "/v1/messages/count_tokens", "/v1/models"];
    if !old.iter().all(|r| routes.iter().any(|x| x == r))
        || routes.iter().any(|r| {
            !old.contains(&r.as_str())
                && !matches!(r.as_str(), "/v1/responses" | "/v1/chat/completions")
        })
    {
        return Err(unavailable());
    }
    if !routes.iter().any(|r| r == "/v1/chat/completions") {
        routes.push("/v1/chat/completions".to_owned());
        let response = state
            .client
            .post(endpoint(&config.upstream, &["key", "update"])?)
            .bearer_auth(&config.master_key)
            .json(&json!({"key":raw,"allowed_routes":routes}))
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|_| unavailable())?;
        if !response.status().is_success() {
            return Err(unavailable());
        }
    }
    Ok(models)
}
#[derive(Deserialize)]
pub(super) struct KeyInfo {
    key_alias: String,
    metadata: Value,
    blocked: Option<bool>,
    deleted_at: Option<String>,
    status: Option<String>,
    expires: Option<String>,
    pub models: Vec<String>,
    pub allowed_routes: Vec<String>,
}
