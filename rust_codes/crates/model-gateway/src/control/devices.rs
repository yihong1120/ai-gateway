use super::records::{self, s, t};
use crate::{ApiError, ApiResult, Service, now, unavailable};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::time::Duration;

pub async fn list(state: &Service, subject: Option<&str>) -> ApiResult<Value> {
    let rows:Vec<Value>=sqlx::query_scalar("SELECT data FROM records WHERE kind='device' AND ($1::text IS NULL OR subject=$1) ORDER BY id").bind(subject).fetch_all(&state.db.pool).await.map_err(|_|unavailable())?;
    let mut values = Vec::with_capacity(rows.len());
    for row in rows {
        let mut out = json!({"confirmation_required":t(&row,"hard_expires_at")?<=now()});
        for field in [
            "id",
            "label",
            "status",
            "created_at",
            "expires_at",
            "hard_expires_at",
            "last_seen_at",
            "reason",
            "acked",
        ] {
            if !row[field].is_null() {
                out[field] = row[field].clone();
            }
        }
        if subject.is_none() {
            out["subject"] = row["subject"].clone();
        }
        values.push(out);
    }
    Ok(json!({"devices":values}))
}
pub async fn deny(db: &mut PgConnection, device: &mut Value, reason: &str) -> ApiResult<()> {
    if device["status"] != "revoked" {
        device["status"] = "revoked".into();
        device["reason"] = reason.into();
        device["revoked_at"] = now().into();
        device["block_synced"] = false.into();
        records::put(db, "device", device).await?;
        records::audit(db, device, &format!("revoked:{reason}")).await?;
    }
    Ok(())
}
pub async fn management(state: &Service, path: &str, payload: &Value) -> ApiResult<()> {
    let req = state
        .client
        .post(
            state
                .config
                .upstream
                .join(path)
                .map_err(|_| unavailable())?,
        )
        .timeout(Duration::from_secs(30))
        .bearer_auth(&state.config.master_key)
        .json(payload);
    let response = req.send().await.map_err(|_| unavailable())?;
    if !response.status().is_success() {
        return Err(unavailable());
    }
    Ok(())
}
pub fn open(state: &Service, row: &Value) -> ApiResult<String> {
    let plaintext = state
        .control
        .cipher
        .decrypt(s(row, "key_box")?)
        .map_err(|_| unavailable())?;
    String::from_utf8(plaintext).map_err(|_| unavailable())
}
pub async fn sync_block(state: &Service, device: &Value) -> ApiResult<bool> {
    if device["block_synced"] == true {
        return Ok(true);
    }
    if device["key_box"].is_null() {
        return Ok(false);
    }
    let key = open(state, device)?;
    if management(state, "/key/update", &json!({"key":key,"blocked":true}))
        .await
        .is_err()
    {
        return Ok(false);
    }
    sqlx::query("UPDATE records SET data=data || '{\"block_synced\":true,\"key_box\":null}'::jsonb WHERE kind='device' AND id=$1 AND data->>'status'='revoked'").bind(s(device,"id")?).execute(&state.db.pool).await.map_err(|_|unavailable())?;
    Ok(true)
}
pub async fn revoke(state: &Service, id: &str, subject: &str, admin: bool) -> ApiResult<Value> {
    let mut tx = records::transaction(state).await?;
    let mut row = records::get(&mut tx, "device", id)
        .await?
        .filter(|r| admin || r["subject"] == subject)
        .ok_or(ApiError::new(404, "ai_access_device_not_found"))?;
    deny(&mut tx, &mut row, "user_revoked").await?;
    tx.commit().await.map_err(|_| unavailable())?;
    let synced = sync_block(state, &row).await?;
    Ok(json!({"status":"revoked","upstream_block_pending":!synced}))
}
pub async fn ensure_key(state: &Service, device: &Value, key: &str) -> ApiResult<()> {
    let cfg = &state.config;
    let id = s(device, "id")?;
    let subject = s(device, "subject")?;
    let mut routes = vec![
        "/v1/messages",
        "/v1/messages/count_tokens",
        "/v1/models",
        "/v1/chat/completions",
    ];
    if cfg.codex.is_some() {
        routes.push("/v1/responses");
    }
    let info = crate::access::key_info(state, &crate::storage::digest(key), id, subject).await?;
    if let Some(info) = info {
        let names: std::collections::HashSet<_> = info.models.iter().collect();
        let mut active: std::collections::HashSet<_> =
            info.allowed_routes.iter().map(String::as_str).collect();
        let missing = active.insert("/v1/chat/completions");
        if names != cfg.models.iter().collect() || active != routes.iter().copied().collect() {
            return Err(unavailable());
        }
        if missing {
            management(
                state,
                "/key/update",
                &json!({"key":key,"allowed_routes":routes}),
            )
            .await?;
        }
        return Ok(());
    }
    management(state,"/key/generate",&json!({"key":key,"key_alias":format!("company-ai-{}-{}",cfg.environment,id),"models":cfg.models,
        "duration":format!("{}s",(t(device,"expires_at")?-now()).max(1)),"rpm_limit":30,"tpm_limit":100000,"allowed_routes":routes,
        "metadata":{"company_ai_device":id,"company_ai_subject":subject,"company_ai_environment":cfg.environment}})).await
}
