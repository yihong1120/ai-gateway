//! Per-owner automatic folder scan. Persist only a complete, consent-checked snapshot.
//! The normal scheduler can subsequently pick these tasks up in their existing phases.
use super::{Result, catalog::OutputCatalog, invalid, receipts::WebUiVerifier};
use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Asia::Taipei;
use company_netask::AccountStore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::{collections::HashSet, time::SystemTime};

pub struct FolderSnapshot {
    pub(crate) owner: String,
    pub(crate) generation: String,
    pub(crate) identity: String,
    pub(crate) documents: Vec<Value>,
}

fn binding_error() -> Box<dyn std::error::Error + Send + Sync> {
    invalid("自動處理已暫停或帳號綁定變更。")
}

fn task_id(owner: &str, identity: &str, id: &str) -> String {
    // The original Python key is sha256(json.dumps([owner,identity,id])). Non-ASCII
    // codepoints, including astral pairs, are ASCII-escaped by its JSON encoder.
    let python = |v: &str| {
        let mut s = String::new();
        for c in serde_json::to_string(v).unwrap().chars() {
            if (' '..='~').contains(&c) {
                s.push(c)
            } else {
                for u in c.encode_utf16(&mut [0; 2]) {
                    s.push_str(&format!("\\u{u:04x}"))
                }
            }
        }
        s
    };
    format!(
        "{:x}",
        Sha256::digest(
            format!("[{}, {}, {}]", python(owner), python(identity), python(id)).as_bytes()
        )
    )
}

fn recorded_at(doc: &Value) -> Result<f64> {
    let raw = doc["date"]
        .as_str()
        .ok_or_else(|| invalid("Missing document record time."))?
        .trim()
        .replace('/', "-")
        .replace(' ', "T");
    if raw.len() <= 10 {
        return Err(invalid("Missing document record time."));
    }
    let ts = if let Ok(t) = DateTime::parse_from_rfc3339(&raw) {
        t.to_utc()
    } else {
        let naive = NaiveDateTime::parse_from_str(&raw, "%Y-%m-%dT%H:%M:%S%.f")?;
        Taipei
            .from_local_datetime(&naive)
            .earliest()
            .ok_or_else(|| invalid("Invalid folder record time."))?
            .to_utc()
    };
    Ok(ts.timestamp_micros() as f64 / 1e6)
}

fn populated(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::Number(v) => v.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

impl OutputCatalog {
    async fn enabled_binding(&self, owner: &str) -> Result<(String, String, f64)> {
        let q = format!(
            "SELECT identity,generation,scan_start FROM {}.accounts WHERE owner=$1 AND enabled",
            self.schema
        );
        sqlx::query_as(&q)
            .bind(owner)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(binding_error)
    }

    /// Persist folder discoveries in the original version-12 database. Concurrent
    /// scanners lock the binding and task rows before selecting the next phase.
    pub async fn remember_snapshot(
        &self,
        owner: &str,
        identity: &str,
        generation: &str,
        docs: &[Value],
    ) -> Result<usize> {
        let mut tx = self.pool.begin().await?;
        let inserted = self
            .write_snapshot(&mut tx, owner, identity, generation, docs)
            .await?;
        tx.commit().await?;
        Ok(inserted)
    }

    pub(crate) async fn write_snapshot(
        &self,
        db: &mut sqlx::PgConnection,
        owner: &str,
        identity: &str,
        generation: &str,
        docs: &[Value],
    ) -> Result<usize> {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_secs_f64();
        let tasks = format!("{}.tasks", self.schema);
        let timeline = format!("{}.task_timeline", self.schema);
        let q = format!(
            "SELECT 1 FROM {}.accounts WHERE owner=$1 AND identity=$2 AND generation=$3 AND enabled FOR SHARE",
            self.schema
        );
        if sqlx::query(&q)
            .bind(owner)
            .bind(identity)
            .bind(generation)
            .fetch_optional(&mut *db)
            .await?
            .is_none()
        {
            return Err(binding_error());
        }
        let encode = |payload: &Value| -> Result<Vec<u8>> {
            Ok(self
                .cipher
                .encrypt(&serde_json::to_vec(
                    &json!({"owner":owner,"value":payload}),
                )?)
                .into_bytes())
        };
        let mut inserted = 0;
        for doc in docs {
            let id = doc["id"]
                .as_str()
                .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
                .ok_or_else(|| invalid("Invalid EIP document id."))?;
            let key = task_id(owner, identity, id);
            let created=sqlx::query(&format!("INSERT INTO {tasks}(id,owner,identity,document_id,phase,payload,updated) VALUES($1,$2,$3,$4,'discovered',$5,$6) ON CONFLICT DO NOTHING"))
                .bind(&key).bind(owner).bind(identity).bind(id).bind(encode(&json!({"document":doc}))?).bind(now).execute(&mut *db).await?.rows_affected()==1;
            sqlx::query(&format!("INSERT INTO {timeline}(task_id,first_detected_at) VALUES($1,$2) ON CONFLICT DO NOTHING"))
                .bind(&key).bind(created.then_some(now)).execute(&mut *db).await?;
            if created {
                inserted += 1;
                continue;
            }
            let row=sqlx::query(&format!("SELECT phase,payload,updated FROM {tasks} WHERE id=$1 AND owner=$2 AND identity=$3 FOR UPDATE")).bind(&key).bind(owner).bind(identity).fetch_one(&mut *db).await?;
            let phase: &str = row.try_get("phase")?;
            if !matches!(phase, "outside_scope" | "discovered" | "no_pdf") {
                continue;
            }
            let mut payload = self.decode_owned(owner, row.try_get("payload")?)?;
            let updated: f64 = row.try_get("updated")?;
            let (mut next, mut next_time) = (phase, updated);
            if phase == "outside_scope" {
                if doc["folder"] != "inbox"
                    || ["source_ids", "output", "import"]
                        .iter()
                        .any(|k| populated(&payload[*k]))
                {
                    continue;
                }
                payload["notice"] = json!("目前仍在待處理文件匣，已依不限日期規則納入。");
                next = "discovered";
                next_time = now;
            } else if phase == "no_pdf"
                && !populated(&payload["no_pdf_recheck_started"])
                && updated <= now - 3600.0
            {
                payload["no_pdf_recheck_started"] = json!(true);
                payload["notice"] = json!("等待重新檢查是否補上 PDF／Word 附件。");
                next = "discovered";
                next_time = now;
            }
            payload["document"] = doc.clone();
            sqlx::query(&format!(
                "UPDATE {tasks} SET payload=$1,phase=$2,updated=$3 WHERE id=$4"
            ))
            .bind(encode(&payload)?)
            .bind(next)
            .bind(next_time)
            .bind(&key)
            .execute(&mut *db)
            .await?;
        }
        Ok(inserted)
    }

    /// Queue one signed-in hourly account's complete EIP snapshot, then select
    /// the same ten pending tasks as the original dispatcher. Only membership
    /// in this snapshot grants the all-date inbox exception.
    pub async fn pending_snapshot(
        &self,
        owner: &str,
        generation: &str,
        identity: &str,
        docs: &[Value],
    ) -> Result<Vec<Value>> {
        self.remember_snapshot(owner, identity, generation, docs)
            .await?;
        let current: std::collections::HashMap<_, _> = docs
            .iter()
            .filter_map(|doc| Some((doc["id"].as_str()?, doc)))
            .collect();
        let mut tx = self.pool.begin().await?;
        let cutoff: f64 = sqlx::query_scalar(&format!("SELECT scan_start FROM {}.accounts WHERE owner=$1 AND identity=$2 AND generation=$3 AND enabled FOR SHARE", self.schema))
            .bind(owner).bind(identity).bind(generation).fetch_optional(&mut *tx).await?.ok_or_else(binding_error)?;
        let rows=sqlx::query(&format!("SELECT id, document_id, phase,payload,updated,retry_at FROM {}.tasks WHERE owner=$1 AND identity=$2 AND phase IN ('discovered','downloaded','converted') AND retry_at=0 ORDER BY updated LIMIT 10",self.schema))
            .bind(owner).bind(identity).fetch_all(&mut *tx).await?;
        let mut batch = Vec::with_capacity(rows.len());
        for row in rows {
            let id: &str = row.try_get("document_id")?;
            let payload = self.decode_owned(owner, row.try_get("payload")?)?;
            let visible = current.get(id);
            let source = visible.copied().unwrap_or(&payload["document"]);
            // A malformed late task must not prevent earlier eligible work.
            let eligible = if visible.is_some() && source["folder"] == "inbox" {
                Some(true)
            } else {
                recorded_at(source).ok().map(|t| t >= cutoff)
            };
            let task = json!({"id":row.try_get::<&str,_>("id")?,"owner":owner,"identity":identity,"document_id":id,
                "phase":row.try_get::<&str,_>("phase")?,"payload":payload,"updated":row.try_get::<f64,_>("updated")?,
                "retry_at":row.try_get::<f64,_>("retry_at")?});
            batch.push(json!({"eligible":eligible,"task":task}));
        }
        tx.commit().await?;
        Ok(batch)
    }

    /// Scan all four folders as the verified WebUI user. Disabled accounts, stale
    /// bindings, truncated snapshots and repeated upstream pages cannot enqueue work.
    pub async fn discover(&self, accounts: &AccountStore, webui: &WebUiVerifier) -> Result<Value> {
        let principal = webui.principal().await?;
        let owner = principal["id"]
            .as_str()
            .filter(|s| {
                !s.is_empty() && matches!(principal["role"].as_str(), Some("user" | "admin"))
            })
            .ok_or_else(|| invalid("Open WebUI 帳號尚未獲准。"))?;
        let generation = self.enabled_binding(owner).await?.1;
        let scan = self
            .scan_account(accounts, owner, &generation, || async {
                let current = webui.principal().await?;
                Ok(current["id"] == owner
                    && matches!(current["role"].as_str(), Some("user" | "admin")))
            })
            .await?;
        let created = self
            .remember_snapshot(owner, &scan.identity, &generation, &scan.documents)
            .await?;
        Ok(json!({"observed": scan.documents.len(), "created": created}))
    }

    /// A scheduler claim supplies the owner and generation. Check current WebUI
    /// membership before logging in, between pages and before committing the snapshot.
    pub async fn scan_account<Fut>(
        &self,
        accounts: &AccountStore,
        owner: &str,
        generation: &str,
        authorised: impl Fn() -> Fut,
    ) -> Result<FolderSnapshot>
    where
        Fut: Future<Output = Result<bool>> + Send,
    {
        self.scan_account_with(accounts, owner, generation, authorised, async |_| Ok(()))
            .await
    }

    /// Run owner-scoped maintenance with the same authenticated session used for discovery.
    pub async fn scan_account_with<Fut>(
        &self,
        accounts: &AccountStore,
        owner: &str,
        generation: &str,
        authorised: impl Fn() -> Fut,
        before_scan: impl AsyncFnOnce(&company_netask::Session) -> Result<()>,
    ) -> Result<FolderSnapshot>
    where
        Fut: Future<Output = Result<bool>> + Send,
    {
        let (identity, current_generation, cutoff) = self.enabled_binding(owner).await?;
        if current_generation != generation || !authorised().await? {
            return Err(binding_error());
        }
        let session = accounts.session(owner, generation).await?;
        if session.identity() != identity {
            return Err(binding_error());
        }
        before_scan(&session).await?;
        let start = DateTime::from_timestamp_micros((cutoff * 1e6) as i64)
            .ok_or_else(|| invalid("Invalid scan origin."))?
            .with_timezone(&Taipei)
            .date_naive()
            .to_string();
        let end = Utc::now().with_timezone(&Taipei).date_naive().to_string();
        let mut docs = Vec::new();
        let mut seen = HashSet::new();
        for folder in ["inbox", "sign", "notify", "sent"] {
            let mut signatures = HashSet::new();
            for page in 0..50 {
                if self.enabled_binding(owner).await?.1 != generation || !authorised().await? {
                    return Err(binding_error());
                }
                let dates = folder != "inbox";
                let batch = session
                    .documents(
                        folder,
                        dates.then_some(start.as_str()),
                        dates.then_some(end.as_str()),
                        page,
                    )
                    .await?;
                let batch = batch
                    .as_array()
                    .ok_or_else(|| invalid("Invalid EIP folder."))?;
                let ids = batch
                    .iter()
                    .map(|v| {
                        v["id"]
                            .as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| invalid("Invalid EIP document."))
                    })
                    .collect::<Result<Vec<_>>>()?;
                if !batch.is_empty() && !signatures.insert(ids.clone()) {
                    return Err(invalid("EIP 分頁重複，已停止本輪掃描。"));
                }
                for (doc, id) in batch.iter().zip(ids) {
                    if (folder == "inbox" || recorded_at(doc)? >= cutoff) && seen.insert(id) {
                        docs.push(doc.clone())
                    }
                }
                if batch.len() < 20 {
                    break;
                }
                if page == 49 {
                    return Err(invalid("EIP 文件匣達到 1000 筆掃描上限，已停止本輪。"));
                }
            }
        }
        if !authorised().await? {
            return Err(binding_error());
        }
        Ok(FolderSnapshot {
            owner: owner.into(),
            generation: generation.into(),
            identity,
            documents: docs,
        })
    }
}
