//! Paid, content-addressed document results. The caller must authorize the owner's
//! original sources before consulting this table and again before starting a producer.
use crate::{Result, catalog::OutputCatalog, invalid};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Row};
use std::{sync::Arc, time::Duration};
const REV: &str = "document-analysis-v1";
pub const UNAVAILABLE: &str = "共用文件快取暫時無法協調；本次未啟動重複判讀，請稍後重試。";
const COOLDOWN: &str = "相同文件的判讀稍早未完成；本次未自動重送，請稍後重試。";
const UNKNOWN: &str = "相同文件的付費判讀已啟動但結果尚待核對；未自動重送。";
pub const CORRUPT: &str = "既有公文判讀紀錄未通過驗證，需人工核對；未重新付費判讀。";

pub enum Reservation {
    Ready(Value),
    Producer(Lease),
}
pub struct Lease {
    db: PgConnection,
    table: String,
    cipher: Arc<fernet::Fernet>,
    scope: String,
    key: String,
}
enum State {
    Missing,
    Ready(Value),
    Unknown,
    Failed,
}

pub fn cache_key(scope: &str, stage: &str, parts: Vec<Value>) -> String {
    let mut material = vec![json!(scope), json!(REV), json!(stage)];
    material.extend(parts);
    let mut value = Value::Array(material);
    value.sort_all_objects();
    format!("{:x}", Sha256::digest(value.to_string()))
}
impl Lease {
    async fn read(&mut self) -> Result<State> {
        let row=sqlx::query(&format!("SELECT state,revision,payload FROM {} WHERE scope=$1 AND key=$2 AND (state IN ('ready','unknown') OR expires_at>CURRENT_TIMESTAMP)",self.table))
            .bind(&self.scope).bind(&self.key).fetch_optional(&mut self.db).await.map_err(|_|invalid(UNAVAILABLE))?;
        let Some(row) = row else {
            return Ok(State::Missing);
        };
        let state: String = row.try_get("state")?;
        if state == "unknown" {
            return Ok(State::Unknown);
        }
        let revision: String = row.try_get("revision")?;
        let payload: Vec<u8> = row.try_get("payload")?;
        let decrypted = std::str::from_utf8(&payload)
            .ok()
            .and_then(|s| self.cipher.decrypt(s).ok())
            .and_then(|s| serde_json::from_slice::<Value>(&s).ok())
            .filter(|v| {
                revision == REV
                    && v["purpose"] == "shared-content-v1"
                    && v["scope"] == self.scope
                    && v["key"] == self.key
                    && v["revision"] == REV
            });
        match (state.as_str(), decrypted) {
            ("ready", Some(v))
                if v["kind"] == "json" && (v["value"].is_object() || v["value"].is_array()) =>
            {
                Ok(State::Ready(v["value"].clone()))
            }
            ("ready", _) => Err(invalid(CORRUPT)),
            ("failed", Some(v)) if v["kind"] == "failure" && v["value"] == "producer_failed" => {
                Ok(State::Failed)
            }
            _ => Ok(State::Missing),
        }
    }
    async fn store(&mut self, state: &str, kind: &str, value: Value) -> Result<()> {
        let payload=self.cipher.encrypt(&serde_json::to_vec(&json!({"purpose":"shared-content-v1","scope":self.scope,"key":self.key,"revision":REV,"kind":kind,"value":value}))?);
        sqlx::query(&format!("INSERT INTO {} (scope,key,revision,state,payload,created_at,expires_at) VALUES ($1,$2,$3,$4,$5,CURRENT_TIMESTAMP,CASE WHEN $4='failed' THEN CURRENT_TIMESTAMP + interval '30 seconds' ELSE 'infinity'::timestamptz END) ON CONFLICT (scope,key) DO UPDATE SET revision=excluded.revision,state=excluded.state,payload=excluded.payload,created_at=excluded.created_at,expires_at=excluded.expires_at",self.table))
            .bind(&self.scope).bind(&self.key).bind(REV).bind(state).bind(payload.as_bytes()).execute(&mut self.db).await.map_err(|_|invalid(UNAVAILABLE))?;
        Ok(())
    }
    pub async fn publish(mut self, value: Value) -> Result<()> {
        if !value.is_object() && !value.is_array() {
            return Err(invalid(CORRUPT));
        }
        self.store("ready", "json", value).await
    }
    pub async fn not_started(mut self) -> Result<()> {
        self.store("failed", "failure", json!("producer_failed"))
            .await
    }
}
impl OutputCatalog {
    pub async fn reserve_analysis(&self, scope: &str, key: &str) -> Result<Reservation> {
        // A session lock must never return to the connection pool on cancellation.
        let db = self
            .pool
            .acquire()
            .await
            .map_err(|_| invalid(UNAVAILABLE))?
            .detach();
        let mut lease = Lease {
            db,
            table: format!("{}.document_analysis_results", self.schema),
            cipher: self.cipher.clone(),
            scope: scope.into(),
            key: key.into(),
        };
        match lease.read().await? {
            State::Ready(v) => return Ok(Reservation::Ready(v)),
            State::Failed => return Err(invalid(COOLDOWN)),
            _ => (),
        }
        let lock = format!("{}:shared-content:{scope}:{key}", self.schema);
        loop {
            let acquired: bool =
                sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1,0))")
                    .bind(&lock)
                    .fetch_one(&mut lease.db)
                    .await
                    .map_err(|_| invalid(UNAVAILABLE))?;
            if acquired {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        match lease.read().await? {
            State::Ready(v) => Ok(Reservation::Ready(v)),
            State::Failed => Err(invalid(COOLDOWN)),
            State::Unknown => Err(invalid(UNKNOWN)),
            State::Missing => {
                lease
                    .store("unknown", "unknown", json!("producer_started"))
                    .await?;
                Ok(Reservation::Producer(lease))
            }
        }
    }
    pub async fn analysis_use(&self, scope: &str, key: &str, owner: &str, job: &str) -> Result<()> {
        if !owner.is_empty() {
            sqlx::query(&format!("INSERT INTO {}.document_analysis_uses(scope,key,owner,job) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",self.schema)).bind(scope).bind(key).bind(owner).bind(job).execute(&self.pool).await.map_err(|_|invalid(UNAVAILABLE))?;
        }
        Ok(())
    }
}
