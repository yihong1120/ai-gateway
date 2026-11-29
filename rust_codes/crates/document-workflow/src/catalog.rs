//! Read verified, owner-bound file receipts from the existing EIP database.
//! Opening the catalog does not initialize a key, create a schema, or run migrations.
use crate::{Result, invalid};
use fernet::Fernet;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row, postgres::PgPoolOptions};
use std::{
    collections::HashMap,
    env,
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone)]
pub struct OutputCatalog {
    pub(crate) pool: PgPool,
    pub(crate) schema: String,
    pub(crate) cipher: std::sync::Arc<Fernet>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct OutputFile {
    pub id: String,
    pub name: String,
    pub state: String,
    pub kind: String,
    pub url: String,
}

impl OutputFile {
    /// Recover visible final artefacts after an interrupted job snapshot. Input PDFs remain internal.
    pub(crate) fn project(mut receipts: Vec<Self>, result: &mut serde_json::Value) {
        if receipts.is_empty() {
            return;
        }
        let mut files = result["files"].as_array().cloned().unwrap_or_default();
        receipts.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        for r in receipts {
            if r.state != "stored" {
                files.retain(|f| f["id"] != r.id);
            } else if r.kind != "eip_source" && !files.iter().any(|f| f["id"] == r.id) {
                files.push(serde_json::json!({"id":r.id,"kind":r.kind,"name":r.name,"url":r.url}));
            }
        }
        result["files"] = serde_json::json!(files);
    }
}

#[derive(Deserialize)]
struct Envelope {
    owner: String,
    value: Receipt,
}
#[derive(Deserialize)]
struct Receipt {
    name: String,
    kind: Option<String>,
    job: Option<String>,
}

pub(crate) fn private_file(path: &Path) -> Result<std::fs::File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.mode() & 0o077 != 0 {
        return Err(invalid("EIP 自動處理金鑰需要既有的私人一般檔案。"));
    }
    Ok(file)
}

fn key_file(path: &Path) -> Result<Fernet> {
    let mut key = String::new();
    private_file(path)?.take(1024).read_to_string(&mut key)?;
    Fernet::new(&key).ok_or_else(|| invalid("EIP 自動處理加密金鑰無效。"))
}

impl OutputCatalog {
    pub async fn connect(dsn: &str, schema: &str, path: &Path) -> Result<Self> {
        if !(schema == "eip"
            || schema.strip_prefix("eip_").is_some_and(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
            }))
        {
            return Err(invalid("EIP_DB_SCHEMA 名稱無效。"));
        }
        if !dsn.starts_with("postgresql://") {
            return Err(invalid("EIP 必須設定 PostgreSQL DATABASE_URL。"));
        }
        let cipher = key_file(path)?;
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .acquire_timeout(Duration::from_secs(5))
            .connect(dsn)
            .await?;
        let statement = format!("SELECT max(version) FROM {schema}.schema_migrations");
        let version: Option<i32> = sqlx::query_scalar(&statement).fetch_one(&pool).await?;
        if version != Some(12) {
            return Err(invalid("EIP 公文資料庫版本不符。"));
        }
        Ok(Self {
            pool,
            schema: schema.to_owned(),
            cipher: std::sync::Arc::new(cipher),
        })
    }

    pub async fn from_env() -> Result<Self> {
        let dsn = env::var("EIP_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| env::var("DATABASE_URL").ok())
            .ok_or_else(|| invalid("EIP 必須設定 PostgreSQL DATABASE_URL。"))?;
        let schema = env::var("EIP_DB_SCHEMA").unwrap_or_else(|_| "eip".into());
        let path = match env::var_os("EIP_AUTOMATION_KEY_FILE") {
            Some(value) => PathBuf::from(value),
            None => PathBuf::from(
                env::var_os("HOME").ok_or_else(|| invalid("EIP 自動處理金鑰路徑未設定。"))?,
            )
            .join(".local/state/ai-gateway/secrets/eip-automation.key"),
        };
        Self::connect(&dsn, &schema, &path).await
    }

    pub async fn account_generation(&self, owner: &str) -> Result<Option<String>> {
        let statement = format!(
            "SELECT generation FROM {}.accounts WHERE owner=$1",
            self.schema
        );
        Ok(sqlx::query_scalar(&statement)
            .bind(owner)
            .fetch_optional(&self.pool)
            .await?)
    }

    pub async fn files_for_jobs(
        &self,
        owner: &str,
        job_ids: &[String],
    ) -> Result<HashMap<String, Vec<OutputFile>>> {
        let mut result = HashMap::new();
        if job_ids.is_empty() {
            return Ok(result);
        }
        let query=format!("SELECT id,state,job_id,payload FROM {}.clarification_outputs
            WHERE owner=$1 AND job_id=ANY($2) AND state IN ('stored','deleting','delete_unknown','deleted')",self.schema);
        let rows = sqlx::query(&query)
            .bind(owner)
            .bind(job_ids)
            .fetch_all(&self.pool)
            .await?;
        for row in rows {
            let id: String = row.try_get("id")?;
            let job: String = row.try_get("job_id")?;
            let payload: Vec<u8> = row.try_get("payload")?;
            let decrypted = self
                .cipher
                .decrypt(std::str::from_utf8(&payload)?)
                .map_err(|_| invalid("EIP 公文收條解密失敗。"))?;
            let envelope: Envelope = serde_json::from_slice(&decrypted)?;
            if envelope.owner != owner {
                return Err(invalid("EIP 公文收條擁有人不符。"));
            }
            if envelope.value.job.as_deref() != Some(&job) {
                return Err(invalid("EIP 公文收條工作編號不符。"));
            }
            let kind = match envelope.value.kind.as_deref() {
                Some("renamed_pdf") => "document_pdf",
                Some(value) => value,
                None => "calendar_csv_pending_reminder",
            };
            let file = OutputFile {
                url: format!("/api/v1/files/{id}/content?attachment=true"),
                id,
                state: row.try_get("state")?,
                name: envelope.value.name,
                kind: kind.to_owned(),
            };
            result.entry(job).or_insert_with(Vec::new).push(file);
        }
        Ok(result)
    }
}

impl OutputCatalog {
    /// Operator metadata only; the encrypted model output is never selected.
    pub async fn analysis_records(
        &self,
        state: Option<&str>,
        limit: u16,
    ) -> Result<Vec<serde_json::Value>> {
        if !matches!(state, None | Some("ready" | "failed" | "unknown"))
            || !(1..=100).contains(&limit)
        {
            return Err(invalid("Invalid analysis selection."));
        }
        let query=format!("SELECT scope,key,state,created_at::text AS created_at FROM {}.document_analysis_results
            WHERE ($1::text IS NULL OR state=$1) ORDER BY created_at DESC,scope,key LIMIT $2",self.schema);
        let rows = sqlx::query(&query)
            .bind(state)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(|row| Ok(serde_json::json!({
            "scope":row.try_get::<String,_>("scope")?, "key":row.try_get::<String,_>("key")?,
            "state":row.try_get::<String,_>("state")?, "created_at":row.try_get::<String,_>("created_at")?
        }))).collect()
    }

    /// Record operator evidence that a previously reserved paid call never began.
    /// The shared Python advisory lock and a row lock serialize this with producers.
    pub async fn confirm_not_started(
        &self,
        scope: &str,
        key: &str,
        actor: &str,
        reason: &str,
    ) -> Result<()> {
        use sha2::{Digest, Sha256};
        if scope.is_empty() || actor.trim().is_empty() || reason.trim().is_empty() {
            return Err(invalid("Operator and evidence are required."));
        }
        let mut txn = self.pool.begin().await?;
        let lock = format!("{}:shared-content:{scope}:{key}", self.schema);
        let locked: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,0))")
                .bind(lock)
                .fetch_one(&mut *txn)
                .await?;
        if !locked {
            return Err(invalid(
                "Analysis is still running; its reservation cannot be released.",
            ));
        }
        let table = format!("{}.document_analysis_results", self.schema);
        let row = sqlx::query(&format!(
            "SELECT state,payload FROM {table} WHERE scope=$1 AND key=$2 FOR UPDATE"
        ))
        .bind(scope)
        .bind(key)
        .fetch_optional(&mut *txn)
        .await?;
        let Some(row) = row else {
            return Err(invalid(
                "Only an uncertain paid reservation can be reconciled.",
            ));
        };
        if row.try_get::<String, _>("state")? != "unknown" {
            return Err(invalid(
                "Only an uncertain paid reservation can be reconciled.",
            ));
        }
        let old: Vec<u8> = row.try_get("payload")?;
        sqlx::query(&format!("INSERT INTO {}.document_analysis_resolutions(scope,key,actor,reason,previous_payload_sha256) VALUES ($1,$2,$3,$4,$5)",self.schema))
            .bind(scope).bind(key).bind(actor).bind(reason).bind(format!("{:x}",Sha256::digest(old))).execute(&mut *txn).await?;
        let checkpoint = serde_json::json!({"purpose":"shared-content-v1","scope":scope,"key":key,
            "revision":"document-analysis-v1","kind":"failure","value":"producer_failed"});
        let payload = self
            .cipher
            .encrypt(&serde_json::to_vec(&checkpoint)?)
            .into_bytes();
        sqlx::query(&format!("UPDATE {table} SET state='failed',payload=$1,expires_at=CURRENT_TIMESTAMP WHERE scope=$2 AND key=$3"))
            .bind(payload).bind(scope).bind(key).execute(&mut *txn).await?;
        txn.commit().await?;
        Ok(())
    }
}
