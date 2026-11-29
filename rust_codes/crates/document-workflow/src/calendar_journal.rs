//! Persist a reservation before an external calendar write. A missing
//! acknowledgement must survive worker restarts and concurrent imports.
use crate::{Result, invalid};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{collections::HashMap, str::FromStr, time::Duration};

#[derive(Clone)]
pub struct Journal(PgPool);
impl Journal {
    pub fn open(dsn: &str, schema: &str) -> Result<Self> {
        if schema.len() > 63
            || !(schema == "eip"
                || schema.strip_prefix("eip_").is_some_and(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                }))
        {
            return Err(invalid("EIP_DB_SCHEMA 名稱無效。"));
        }
        let opts = PgConnectOptions::from_str(dsn)?
            .options([("search_path", schema), ("statement_timeout", "15000")]);
        Ok(Self(
            PgPoolOptions::new()
                .max_connections(4)
                .acquire_timeout(Duration::from_secs(5))
                .connect_lazy_with(opts),
        ))
    }
    /// Serialize with every deployed interactive and scheduled calendar writer.
    pub async fn write_lock(&self) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
        let mut tx = self.0.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended(current_schema()||':visible_calendar_import',0))").execute(&mut *tx).await?;
        Ok(tx)
    }
    pub async fn statuses(&self, keys: &[String]) -> Result<HashMap<String, String>> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT key,status FROM writes WHERE key=ANY($1)")
                .bind(keys)
                .fetch_all(&self.0)
                .await?;
        Ok(rows.into_iter().collect())
    }
    pub async fn recorded_events(&self, keys: &[String]) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT DISTINCT event_id FROM event_receipts WHERE key=ANY($1) ORDER BY event_id",
        )
        .bind(keys)
        .fetch_all(&self.0)
        .await?)
    }
    pub async fn reserve(&self, key: &str) -> Result<bool> {
        let row=sqlx::query("INSERT INTO writes VALUES($1,'unknown',extract(epoch from clock_timestamp())) ON CONFLICT DO NOTHING").bind(key).execute(&self.0).await?;
        Ok(row.rows_affected() == 1)
    }
    pub async fn source_manifest(&self, key: &str) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT manifest FROM source_manifests WHERE key=$1")
                .bind(key)
                .fetch_optional(&self.0)
                .await?,
        )
    }
    pub async fn reserve_source(&self, key: &str, manifest: &str) -> Result<bool> {
        let mut tx = self.0.begin().await?;
        sqlx::query("INSERT INTO source_manifests VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(key)
            .bind(manifest)
            .execute(&mut *tx)
            .await?;
        let actual: String =
            sqlx::query_scalar("SELECT manifest FROM source_manifests WHERE key=$1 FOR UPDATE")
                .bind(key)
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(actual == manifest)
    }
    pub async fn reserve_event(&self, mut keys: Vec<String>) -> Result<String> {
        // The runtime holds the same schema-wide calendar lock as older writers.
        // Serialize absent alias rows too when two native clients reserve directly.
        keys.sort_unstable();
        keys.dedup();
        let mut tx = self.0.begin().await?;
        for key in &keys {
            sqlx::query(
                "SELECT pg_advisory_xact_lock(hashtextextended(current_schema()||':event:'||$1,0))",
            )
            .bind(key)
            .execute(&mut *tx)
            .await?;
        }
        let states: Vec<String> = sqlx::query_scalar(
            "SELECT status FROM writes WHERE key=ANY($1) ORDER BY key FOR UPDATE",
        )
        .bind(&keys)
        .fetch_all(&mut *tx)
        .await?;
        let state = if states.iter().any(|s| s == "unknown") {
            "unknown"
        } else if states.iter().any(|s| s == "done") {
            sqlx::query("INSERT INTO writes SELECT k,'done',extract(epoch from clock_timestamp()) FROM unnest($1::text[]) k ON CONFLICT DO NOTHING").bind(&keys).execute(&mut *tx).await?;
            "done"
        } else {
            sqlx::query("INSERT INTO writes SELECT k,'unknown',extract(epoch from clock_timestamp()) FROM unnest($1::text[]) k").bind(&keys).execute(&mut *tx).await?;
            "reserved"
        };
        tx.commit().await?;
        Ok(state.to_owned())
    }
    pub async fn done(&self, keys: &[String], event: Option<&str>) -> Result<()> {
        let mut tx = self.0.begin().await?;
        sqlx::query("UPDATE writes SET status='done',updated=extract(epoch from clock_timestamp()) WHERE key=ANY($1)").bind(keys).execute(&mut *tx).await?;
        if let Some(event) = event.filter(|s| !s.is_empty()) {
            sqlx::query("INSERT INTO event_receipts SELECT DISTINCT k,$2::text,extract(epoch from transaction_timestamp()) FROM unnest($1::text[]) k ON CONFLICT(key) DO UPDATE SET event_id=EXCLUDED.event_id,updated=EXCLUDED.updated").bind(keys).bind(event).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
