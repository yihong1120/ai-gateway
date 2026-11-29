//! Worker state for verified reminder choices in the existing EIP database.
//! The calling adapter must authenticate the owner and resolve the chat on WebUI.
use crate::{Result, catalog::OutputCatalog, invalid};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Row, postgres::PgRow};
use std::collections::BTreeMap;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reminder {
    pub calendar_rows: Vec<BTreeMap<String, String>>,
    pub job_plan: JobPlan,
    pub selected_deadline_indices: Vec<(i64, i64)>,
    pub unresolved_operation_index: i64,
    pub source_file_ids: Vec<String>,
    pub csv_base_name: String,
    pub batch_mode: bool,
}

fn yes() -> bool {
    true
}
fn one() -> u8 {
    1
}
fn scope_default() -> String {
    "current_uploads".into()
}
fn anchor_default() -> String {
    "verified_document_deadline".into()
}
fn request_default() -> String {
    "none".into()
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outputs {
    #[serde(default = "yes")]
    pub renamed_pdf: bool,
    #[serde(default = "yes")]
    pub editable_docx: bool,
    #[serde(default = "yes")]
    pub calendar_csv: bool,
}
impl Default for Outputs {
    fn default() -> Self {
        Self {
            renamed_pdf: true,
            editable_docx: true,
            calendar_csv: true,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub operation: String,
    #[serde(default = "anchor_default")]
    pub anchor: String,
    pub target: String,
    pub offset_days: i32,
    pub title: String,
    #[serde(default = "yes")]
    pub all_day: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncRequest {
    #[serde(default = "request_default")]
    pub request: String,
}
impl Default for SyncRequest {
    fn default() -> Self {
        Self {
            request: request_default(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobPlan {
    #[serde(default = "one")]
    pub version: u8,
    #[serde(default = "scope_default")]
    pub scope: String,
    #[serde(default)]
    pub outputs: Outputs,
    #[serde(default)]
    pub calendar_operations: Vec<Operation>,
    #[serde(default)]
    pub eip_calendar: SyncRequest,
    #[serde(default)]
    pub needs_clarification: bool,
    #[serde(default)]
    pub clarification: Option<String>,
}

impl Reminder {
    pub fn parse(raw: &str) -> Result<Self> {
        let mut v: serde_json::Value = serde_json::from_str(raw)?;
        if let Some(outputs) = v
            .pointer_mut("/job_plan/outputs")
            .and_then(|x| x.as_object_mut())
        {
            outputs.remove("searchable_ocr_pdf");
        }
        let mut result: Self = serde_json::from_value(v)?;
        let p = &mut result.job_plan;
        p.scope = p.scope.trim().into();
        p.eip_calendar.request = p.eip_calendar.request.trim().into();
        if let Some(c) = &mut p.clarification {
            *c = c.trim().to_owned()
        }
        for o in &mut p.calendar_operations {
            o.title = o.title.trim().to_owned();
            o.operation = o.operation.trim().into();
            o.anchor = o.anchor.trim().into();
            o.target = o.target.trim().into();
            if o.operation != "add_relative_reminder"
                || o.anchor != "verified_document_deadline"
                || !matches!(
                    o.target.as_str(),
                    "single_verified_deadline" | "all_verified_deadlines"
                )
                || !(-365..=365).contains(&o.offset_days)
                || !o.all_day
                || o.title.is_empty()
                || o.title.chars().count() > 120
                || o.title.contains(['\r', '\n', '\0'])
            {
                return Err(invalid("Invalid verified reminder operation."));
            }
        }
        if p.version != 1
            || p.scope != "current_uploads"
            || p.calendar_operations.len() > 10
            || !matches!(
                p.eip_calendar.request.as_str(),
                "none" | "preview" | "write_after_confirmation"
            )
            || !p.calendar_operations.is_empty()
                && !p.outputs.calendar_csv
                && p.eip_calendar.request == "none"
            || p.needs_clarification != p.clarification.as_ref().is_some_and(|c| !c.is_empty())
            || p.clarification
                .as_ref()
                .is_some_and(|c| c.chars().count() > 300 || c.contains(['\r', '\n', '\0']))
        {
            return Err(invalid("Invalid document reminder plan."));
        }
        Ok(result)
    }
}

#[derive(Debug, Serialize)]
pub struct Record {
    pub owner: String,
    pub chat: String,
    pub fingerprint: String,
    pub payload: Reminder,
    pub generation: i64,
    pub created_at: f64,
    pub expires_at: f64,
}

fn text_field(value: &str) -> Result<&str> {
    let v = value.trim();
    if v.is_empty() {
        return Err(invalid(
            "A verified chat, owner and attachment fingerprint are required.",
        ));
    }
    Ok(v)
}

impl OutputCatalog {
    fn continuation(&self, owner: &str, row: PgRow) -> Result<Record> {
        let protected = self.decode_owned(owner, row.try_get("payload")?)?;
        let serialized = protected
            .as_str()
            .ok_or_else(|| invalid("Invalid encrypted clarification."))?;
        Ok(Record {
            owner: owner.into(),
            chat: row.try_get("chat")?,
            fingerprint: row.try_get("fingerprint")?,
            payload: Reminder::parse(serialized)?,
            generation: row.try_get("generation")?,
            created_at: row.try_get("created_at")?,
            expires_at: row.try_get("expires_at")?,
        })
    }

    fn protected_reminder(&self, owner: &str, payload: &Reminder) -> Result<Vec<u8>> {
        let raw = serde_json::to_string(payload)?;
        let validated = Reminder::parse(&raw)?;
        let envelope = json!({"owner":owner,"value":serde_json::to_string(&validated)?});
        Ok(self
            .cipher
            .encrypt(&serde_json::to_vec(&envelope)?)
            .into_bytes())
    }

    pub async fn put_continuation(
        &self,
        owner: &str,
        chat: &str,
        fingerprint: &str,
        payload: &Reminder,
        ttl: f64,
    ) -> Result<Record> {
        let (owner, chat, fingerprint) = (
            text_field(owner)?,
            text_field(chat)?,
            text_field(fingerprint)?,
        );
        if !ttl.is_finite() || ttl <= 0.0 {
            return Err(invalid("Invalid continuation lifetime."));
        }
        let encrypted = self.protected_reminder(owner, payload)?;
        let table = format!("{}.pending_clarifications", self.schema);
        let mut tx = self.pool.begin().await?;
        sqlx::query(&format!("DELETE FROM {table} WHERE (owner,chat) IN (SELECT owner,chat FROM {table} WHERE expires_at<=extract(epoch FROM clock_timestamp()) ORDER BY expires_at LIMIT 1000 FOR UPDATE SKIP LOCKED)")).execute(&mut *tx).await?;
        let row=sqlx::query(&format!("INSERT INTO {table}(owner,chat,fingerprint,payload,created_at,expires_at) VALUES($1,$2,$3,$4,extract(epoch FROM clock_timestamp()),extract(epoch FROM clock_timestamp())+$5::double precision) ON CONFLICT(owner,chat) DO UPDATE SET generation=excluded.generation,fingerprint=excluded.fingerprint,payload=excluded.payload,created_at=excluded.created_at,expires_at=excluded.expires_at,claimed=FALSE RETURNING *"))
            .bind(owner).bind(chat).bind(fingerprint).bind(encrypted).bind(ttl).fetch_one(&mut *tx).await?;
        let record = self.continuation(owner, row)?;
        tx.commit().await?;
        Ok(record)
    }

    pub async fn get_continuation(
        &self,
        owner: &str,
        chat: &str,
        claimed: bool,
    ) -> Result<Option<Record>> {
        let owner = text_field(owner)?;
        sqlx::query(&format!("SELECT * FROM {}.pending_clarifications WHERE owner=$1 AND chat=$2 AND claimed=$3 AND expires_at>extract(epoch FROM clock_timestamp())",self.schema)).bind(owner).bind(text_field(chat)?).bind(claimed).fetch_optional(&self.pool).await?
            .map(|row|self.continuation(owner,row)).transpose()
    }

    pub async fn claim_continuation(
        &self,
        owner: &str,
        chat: &str,
        fingerprint: &str,
        generation: Option<i64>,
    ) -> Result<Option<Record>> {
        let (owner, chat, fingerprint) = (
            text_field(owner)?,
            text_field(chat)?,
            text_field(fingerprint)?,
        );
        let mut tx = self.pool.begin().await?;
        let table = format!("{}.pending_clarifications", self.schema);
        let row=sqlx::query(&format!("UPDATE {table} SET claimed=TRUE,generation=nextval(pg_get_serial_sequence('{table}','generation')) WHERE owner=$1 AND chat=$2 AND fingerprint=$3 AND NOT claimed AND expires_at>extract(epoch FROM clock_timestamp()) AND ($4::bigint IS NULL OR generation=$4) RETURNING *"))
            .bind(owner).bind(chat).bind(fingerprint).bind(generation).fetch_optional(&mut *tx).await?;
        let record = row.map(|row| self.continuation(owner, row)).transpose()?;
        tx.commit().await?;
        Ok(record)
    }

    pub async fn advance_continuation(
        &self,
        owner: &str,
        chat: &str,
        generation: i64,
        payload: &Reminder,
    ) -> Result<bool> {
        let owner = text_field(owner)?;
        let encrypted = self.protected_reminder(owner, payload)?;
        let q = format!(
            "UPDATE {}.pending_clarifications SET claimed=FALSE,payload=$1 WHERE owner=$2 AND chat=$3 AND generation=$4 AND claimed AND expires_at>extract(epoch FROM clock_timestamp())",
            self.schema
        );
        Ok(sqlx::query(&q)
            .bind(encrypted)
            .bind(owner)
            .bind(text_field(chat)?)
            .bind(generation)
            .execute(&self.pool)
            .await?
            .rows_affected()
            == 1)
    }

    pub async fn finalize_continuation(
        &self,
        owner: &str,
        chat: &str,
        generation: i64,
    ) -> Result<bool> {
        let q = format!(
            "DELETE FROM {}.pending_clarifications WHERE owner=$1 AND chat=$2 AND generation=$3 AND claimed",
            self.schema
        );
        Ok(sqlx::query(&q)
            .bind(text_field(owner)?)
            .bind(text_field(chat)?)
            .bind(generation)
            .execute(&self.pool)
            .await?
            .rows_affected()
            == 1)
    }

    pub async fn discard_continuation(
        &self,
        owner: &str,
        chat: &str,
        generation: Option<i64>,
    ) -> Result<bool> {
        let q = format!(
            "DELETE FROM {}.pending_clarifications WHERE owner=$1 AND chat=$2 AND ($3::bigint IS NULL OR generation=$3)",
            self.schema
        );
        Ok(sqlx::query(&q)
            .bind(text_field(owner)?)
            .bind(text_field(chat)?)
            .bind(generation)
            .execute(&self.pool)
            .await?
            .rows_affected()
            == 1)
    }
}
