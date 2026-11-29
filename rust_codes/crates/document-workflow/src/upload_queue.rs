//! Register a verified WebUI document turn in the same transaction domain as WorkQueue.
use crate::{Result, invalid};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{str::FromStr, time::Duration};
use uuid::Uuid;

#[derive(Clone)]
pub struct UploadQueue {
    pool: PgPool,
    mutation_lock: i64,
}

#[derive(Deserialize)]
struct Payload {
    operation: String,
    sources: Vec<Value>,
    valves: Value,
    content_hash: String,
}

impl UploadQueue {
    pub fn from_pool(pool: PgPool, mutation_lock: i64) -> Self {
        Self {
            pool,
            mutation_lock,
        }
    }

    pub fn open(dsn: &str, schema: &str) -> Result<Self> {
        if schema.len() > 63
            || !(schema == "company_agent"
                || schema.strip_prefix("company_agent_").is_some_and(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                }))
        {
            return Err(invalid("Agent PostgreSQL schema 名稱無效。"));
        }
        let opts = PgConnectOptions::from_str(dsn)?.options([
            ("search_path", schema),
            ("lock_timeout", "5000"),
            ("statement_timeout", "30000"),
        ]);
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .connect_lazy_with(opts);
        let hash = Sha256::digest(format!("{schema}:mutations").as_bytes());
        Ok(Self {
            pool,
            mutation_lock: i64::from_be_bytes(hash[..8].try_into()?),
        })
    }

    /// Notify the existing chat outbox after a receipt changes for this application's document job.
    pub async fn output_changed(&self, owner: &str, job: &str) -> Result<bool> {
        let updated = sqlx::query("UPDATE web_jobs SET chat_version=chat_version+1 WHERE owner=$1 AND id=$2 AND kind='document'")
            .bind(owner).bind(job).execute(&self.pool).await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn submit(
        &self,
        owner: &str,
        chat: &str,
        request: &str,
        canonical_payload: &str,
        max_pending: i64,
        max_per_owner: i64,
    ) -> Result<String> {
        let mut tx = self.pool.begin().await?;
        let id = self
            .submit_in(
                &mut tx,
                owner,
                chat,
                request,
                canonical_payload,
                max_pending,
                max_per_owner,
            )
            .await?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn submit_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        owner: &str,
        chat: &str,
        request: &str,
        canonical_payload: &str,
        max_pending: i64,
        max_per_owner: i64,
    ) -> Result<String> {
        if [owner, chat, request]
            .iter()
            .any(|k| k.trim().is_empty() || k.chars().count() > 255)
        {
            return Err(invalid("缺少有效工作識別。"));
        }
        let p: Payload = serde_json::from_str(canonical_payload)?;
        if (p.sources.is_empty() && p.operation == "document") || p.sources.len() > 50 {
            return Err(invalid("請附加本次公文，並依批次上限分批。"));
        }
        if !matches!(p.operation.as_str(), "document" | "document_continuation")
            || (p.operation == "document_continuation" && !p.sources.is_empty())
            || !p.valves.is_object()
            || p.content_hash.is_empty()
            || p.sources.iter().any(|v| {
                v.get("id")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
            })
        {
            return Err(invalid("公文工作內容不符。"));
        }
        let digest = format!("{:x}", Sha256::digest(canonical_payload.as_bytes()));
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(self.mutation_lock)
            .execute(&mut **tx)
            .await?;
        let prior: Option<(String, String)> = sqlx::query_as(
            "SELECT id, request_hash FROM web_jobs
             WHERE owner = $1 AND chat = $2 AND (request_id = $3 OR $3 = ANY(request_aliases))",
        )
        .bind(owner)
        .bind(chat)
        .bind(request)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some((id, hash)) = prior {
            if hash != digest {
                return Err(invalid("同一訊息附件或設定已變更，請另送新訊息。"));
            }
            return Ok(id);
        }
        let active: Option<String> = sqlx::query_scalar(
            "SELECT id FROM web_jobs
             WHERE owner = $1 AND chat = $2 AND kind = 'document' AND request_hash = $3
               AND status IN ('queued', 'running') ORDER BY created, id LIMIT 1",
        )
        .bind(owner)
        .bind(chat)
        .bind(&digest)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(id) = active {
            sqlx::query(
                "UPDATE web_jobs SET request_aliases=array_append(request_aliases,$1) WHERE id=$2",
            )
            .bind(request)
            .bind(&id)
            .execute(&mut **tx)
            .await?;
            return Ok(id);
        }
        let (total, owned): (i64, i64) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE owner = $1)
             FROM web_jobs WHERE status IN ('queued', 'running')",
        )
        .bind(owner)
        .fetch_one(&mut **tx)
        .await?;
        if total >= max_pending {
            return Err(invalid("工作佇列已滿，請稍後再送。"));
        }
        if owned >= max_per_owner {
            return Err(invalid(
                "本人的待處理工作已達上限，請等待完成或取消部分工作。",
            ));
        }
        let key = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO web_jobs(id, owner, subject, chat, request_id, request_hash, status, payload, progress, created, kind)
             VALUES ($1, $2, $3, $4, $5, $6, 'queued', $7, '等待公文背景處理', extract(epoch from clock_timestamp()), 'document')",
        )
        .bind(&key)
        .bind(owner)
        .bind(format!("document:{owner}"))
        .bind(chat)
        .bind(request)
        .bind(digest)
        .bind(canonical_payload)
        .execute(&mut **tx)
        .await?;
        Ok(key)
    }
}

/// Session lease held only by a dispatcher configured to serve native upload jobs.
pub fn document_worker_key(schema: &str) -> i64 {
    let hash = Sha256::digest(format!("{schema}:native-document-v1").as_bytes());
    i64::from_be_bytes(hash[..8].try_into().unwrap())
}
