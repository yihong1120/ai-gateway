use std::collections::HashMap;

use serde_json::{Value, json};

use super::{
    devices,
    records::{self, s, t},
};
use crate::{ApiResult, Service, now, unavailable};

pub async fn cycle(state: &Service) -> ApiResult<()> {
    let devices: Vec<Value> =
        sqlx::query_scalar("SELECT data FROM records WHERE kind='device' ORDER BY id")
            .fetch_all(&state.db.pool)
            .await
            .map_err(|_| unavailable())?;
    let mut allowed = HashMap::new();
    for snapshot in devices {
        let result = check(state, &snapshot, &mut allowed).await;
        if result.is_err() {
            eprintln!("company AI device maintenance deferred");
        }
    }
    let mut tx = records::transaction(state).await?;
    sqlx::query("DELETE FROM records WHERE kind='enrollment' AND (data->>'expires_at')::bigint<$1")
        .bind(now() - 86400)
        .execute(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
    sqlx::query("DELETE FROM audit WHERE at<$1")
        .bind(now() - 91 * 86400)
        .execute(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
    tx.commit().await.map_err(|_| unavailable())
}
async fn check(
    state: &Service,
    snapshot: &Value,
    allowed: &mut HashMap<String, bool>,
) -> ApiResult<()> {
    let id = s(snapshot, "id")?;
    let mut tx = records::transaction(state).await?;
    let Some(mut device) = records::get(&mut tx, "device", id).await? else {
        return Ok(());
    };
    let confirmed = t(&device, "hard_expires_at")?;
    let expires = t(&device, "expires_at")?;
    if device["status"] != "revoked" {
        let abandoned = if device["acked"] == true {
            false
        } else {
            let row:Option<Value>=sqlx::query_scalar("SELECT data FROM records WHERE kind='enrollment' AND data->>'device_id'=$1 LIMIT 1")
                .bind(id).fetch_optional(&mut *tx).await.map_err(|_|unavailable())?;
            row.as_ref()
                .and_then(|v| {
                    v["delivery_until"]
                        .as_i64()
                        .or_else(|| v["activation_until"].as_i64())
                        .or_else(|| v["expires_at"].as_i64())
                })
                .unwrap_or(0)
                <= now()
        };
        let at = now();
        if confirmed.min(expires) <= at || abandoned {
            devices::deny(
                &mut tx,
                &mut device,
                if confirmed <= at {
                    "confirmation_expired"
                } else {
                    "lease_or_delivery_expired"
                },
            )
            .await?;
        }
    }
    tx.commit().await.map_err(|_| unavailable())?;
    if device["status"] == "revoked" {
        devices::sync_block(state, &device).await?;
        return Ok(());
    }
    let sub = s(&device, "subject")?;
    let member = if let Some(value) = allowed.get(sub) {
        *value
    } else {
        let value = state.directory.allowed(state, sub, true, false).await?;
        allowed.insert(sub.to_owned(), value);
        value
    };
    if !member {
        state.db.revoke_membership(sub).await?;
        return Ok(());
    }
    if device["status"] == "active"
        && device["acked"] == true
        && expires - now() <= 7 * 86400
        && expires.min(confirmed) > now()
    {
        let new_expiry = (now() + 30 * 86400).min(confirmed);
        devices::management(state,"/key/update",&json!({"key":devices::open(state,&device)?,"duration":format!("{}s",(new_expiry-now()).max(1))})).await?;
        let mut tx = records::transaction(state).await?;
        if let Some(mut current) = records::get(&mut tx, "device", id).await?
            && current["status"] == "active"
            && t(&current, "expires_at")?.min(t(&current, "hard_expires_at")?) > now()
        {
            current["expires_at"] = new_expiry.min(t(&current, "hard_expires_at")?).into();
            records::put(&mut tx, "device", &current).await?;
            records::audit(&mut tx, &current, "renewed").await?;
        }
        tx.commit().await.map_err(|_| unavailable())?;
    }
    Ok(())
}
