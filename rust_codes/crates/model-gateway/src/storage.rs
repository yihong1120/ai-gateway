use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{
    PgPool, Postgres,
    pool::PoolConnection,
    postgres::{PgConnectOptions, PgPoolOptions},
};

use crate::{ApiError, ApiResult, invalid_key, now, unavailable};

pub(super) fn digest(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

#[derive(Deserialize)]
pub(super) struct Device {
    pub id: String,
    pub subject: String,
    status: String,
    expires_at: i64,
    hard_expires_at: i64,
    acked: bool,
    #[serde(default)]
    delivery_until: i64,
    #[serde(default)]
    pub codex_enabled: bool,
    pub antigravity_models: Option<Vec<String>>,
}

impl Device {
    fn verified(value: Option<Value>, at: i64) -> ApiResult<Self> {
        let device: Self =
            serde_json::from_value(value.ok_or_else(invalid_key)?).map_err(|_| unavailable())?;
        if device.status != "active" {
            return Err(invalid_key());
        }
        if device.expires_at.min(device.hard_expires_at) <= at {
            return Err(ApiError::new(401, "ai_access_confirmation_required"));
        }
        if !device.acked && device.delivery_until <= at {
            return Err(ApiError::new(401, "ai_access_activation_required"));
        }
        if device.subject.is_empty() || device.subject.chars().count() > 128 {
            return Err(unavailable());
        }
        Ok(device)
    }
}

pub(super) struct Registry {
    pub(super) pool: PgPool,
    // Holds the same exclusive runtime lease as the Python service. A staged
    // instance cannot race the control plane's whole-document record writes.
    _lease: PoolConnection<Postgres>,
}

impl Registry {
    pub async fn connect(
        dsn: &PgConnectOptions,
        schema: &str,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        if !crate::config::schema_valid(schema) {
            return Err("invalid registry schema".into());
        }
        let options = dsn.clone().options([
            ("search_path", schema),
            ("lock_timeout", "5000"),
            ("statement_timeout", "30000"),
        ]);
        let pool = PgPoolOptions::new()
            .max_connections(9)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(options)
            .await?;
        let mut lease = pool.acquire().await?;
        let granted: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1,0))")
                .bind(format!("{schema}:runtime"))
                .fetch_one(&mut *lease)
                .await?;
        if !granted {
            return Err(
                "company AI registry already in use; use an isolated registry for validation"
                    .into(),
            );
        }
        let versions: Vec<i32> = sqlx::query_scalar("SELECT version FROM schema_version")
            .fetch_all(&pool)
            .await?;
        if versions != [1] {
            return Err("unsupported registry schema version".into());
        }
        Ok(Self {
            pool,
            _lease: lease,
        })
    }

    pub async fn throttle(&self, addr: &str) -> ApiResult<()> {
        self.limit("inference", addr, 300, 60).await
    }

    pub async fn limit(&self, scope: &str, addr: &str, maximum: i32, window: i64) -> ApiResult<()> {
        let mut tx = self.pool.begin().await.map_err(|_| unavailable())?;
        let at = now();
        let ok: Option<String> = sqlx::query_scalar(
            "INSERT INTO limits VALUES ($1,1,$2) ON CONFLICT(id) DO UPDATE SET
            count=CASE WHEN limits.until<=$3 THEN 1 ELSE limits.count+1 END,
            until=CASE WHEN limits.until<=$3 THEN excluded.until ELSE limits.until END
            WHERE limits.until<=$3 OR limits.count<$4 RETURNING id",
        )
        .bind(format!("{scope}:{}", digest(addr)))
        .bind(at + window)
        .bind(at)
        .bind(maximum)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
        sqlx::query("DELETE FROM limits WHERE until<=$1")
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(|_| unavailable())?;
        tx.commit().await.map_err(|_| unavailable())?;
        ok.map(|_| ()).ok_or(ApiError::rate_limited(window))
    }

    pub async fn by_key(&self, hash: &str) -> ApiResult<Device> {
        let row: Option<Value> = sqlx::query_scalar(
            "SELECT data FROM records WHERE kind='device' AND data->>'key_hash'=$1",
        )
        .bind(hash)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| unavailable())?;
        Device::verified(row, now())
    }

    pub async fn touch(&self, hash: &str, grants: Option<&Vec<String>>) -> ApiResult<Device> {
        let mut tx = self.pool.begin().await.map_err(|_| unavailable())?;
        let row: Option<Value> = sqlx::query_scalar(
            "SELECT data FROM records WHERE kind='device' AND data->>'key_hash'=$1 FOR UPDATE",
        )
        .bind(hash)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
        let at = now();
        let mut device = Device::verified(row, at)?;
        let mut patch = serde_json::json!({"last_seen_at":at});
        if let Some(models) = grants {
            patch["antigravity_models"] = serde_json::json!(models);
            device.antigravity_models = Some(models.clone());
        }
        sqlx::query("UPDATE records SET data=data || $2 WHERE kind='device' AND id=$1")
            .bind(&device.id)
            .bind(patch)
            .execute(&mut *tx)
            .await
            .map_err(|_| unavailable())?;
        tx.commit().await.map_err(|_| unavailable())?;
        Ok(device)
    }

    pub async fn revoke_membership(&self, subject: &str) -> ApiResult<()> {
        let at = now();
        let patch = serde_json::json!({"status":"revoked","reason":"membership_removed","revoked_at":at,"block_synced":false});
        sqlx::query("WITH removed AS (UPDATE records SET data=data || $2 WHERE kind='device' AND subject=$1
                     AND data->>'status' IN ('active','provisioning') RETURNING id)
                     INSERT INTO audit(at,event,subject,device) SELECT $3,'revoked:membership_removed',$1,id FROM removed")
            .bind(subject).bind(patch).bind(at).execute(&self.pool).await.map_err(|_| unavailable())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lease_and_delivery_boundaries_match_current_and_legacy_records() {
        let mut v = json!({"id":"d","subject":"s","status":"active","expires_at":99,"hard_expires_at":98,"acked":true});
        assert!(Device::verified(Some(v.clone()), 97).is_ok());
        assert_eq!(
            Device::verified(Some(v.clone()), 98).err().unwrap().code,
            "ai_access_confirmation_required"
        );
        v["acked"] = false.into();
        assert_eq!(
            Device::verified(Some(v.clone()), 97).err().unwrap().code,
            "ai_access_activation_required"
        );
        v["delivery_until"] = 98.into();
        assert!(Device::verified(Some(v.clone()), 97).is_ok());
        v["status"] = "revoked".into();
        assert_eq!(
            Device::verified(Some(v), 97).err().unwrap().code,
            "ai_access_invalid_key"
        );
    }
}
