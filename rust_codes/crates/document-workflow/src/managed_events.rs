//! Encrypted v12 provenance for EIP events created by the workflow.
use crate::{Result, catalog::OutputCatalog, invalid};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Operation {
    Begin {
        identity: String,
        key: String,
    },
    Register {
        identity: String,
        event: String,
        key: String,
        line: String,
        detail: Value,
        aliases: Vec<String>,
    },
    Advance {
        identity: String,
        before: Value,
        after: Value,
    },
    Due {
        identity: String,
        keys: Option<Vec<String>>,
        limit: i64,
    },
    Managed {
        event: String,
    },
    Unresolved {
        identity: String,
    },
    Attention {
        identity: String,
    },
    State {
        identity: String,
        event: String,
        state: String,
    },
    Backup {
        identity: String,
        event: String,
        value: Value,
    },
}

pub(super) fn normalized(mut detail: Value) -> Result<Value> {
    let row = detail
        .get_mut(0)
        .and_then(Value::as_array_mut)
        .filter(|r| r.len() >= 43)
        .ok_or_else(|| invalid("行程快照不完整，未清理。"))?;
    // Element 1 is the per-request edit form token, not part of the saved event.
    row[1] = Value::String(String::new());
    Ok(detail)
}
fn scope(identity: &str, event: &str) -> String {
    format!("calendar-managed:{identity}:{event}")
}

pub(crate) struct ManagedRow {
    pub(crate) metadata: Value,
    pub(crate) payload: Vec<u8>,
    pub(crate) backup: Option<Vec<u8>>,
}

impl OutputCatalog {
    pub(crate) async fn due_managed(
        &self,
        identity: &str,
        keys: Option<Vec<String>>,
        limit: i64,
        full: bool,
    ) -> Result<Vec<ManagedRow>> {
        let select=format!("SELECT jsonb_build_object('identity',identity,'event_id',event_id,'source_key',source_key,'state',state,
                'next_check',next_check,'created_at',created_at,'updated_at',updated_at) AS metadata,payload,
                CASE WHEN $4 THEN backup ELSE NULL END AS backup FROM {s}.calendar_managed_events m
                WHERE identity=$1 AND state='ready' AND (($2::text[] IS NULL AND next_check<=extract(epoch FROM clock_timestamp())) OR
                (source_key=ANY($2) OR EXISTS(SELECT 1 FROM {s}.event_receipts r WHERE r.event_id=m.event_id AND r.key=ANY($2))))
                ORDER BY next_check,event_id LIMIT $3", s=self.schema);
        let rows = sqlx::query(&select)
            .bind(identity)
            .bind(keys)
            .bind(limit)
            .bind(full)
            .fetch_all(&self.pool)
            .await?;
        let mut result = Vec::with_capacity(rows.len());
        for row in rows {
            let mut metadata: Value = row.try_get("metadata")?;
            let event = metadata["event_id"]
                .as_str()
                .ok_or_else(|| invalid("行程快照不完整，未清理。"))?;
            let payload: Vec<u8> = row.try_get("payload")?;
            metadata["value"] = self.decode_owned(&scope(identity, event), &payload)?;
            result.push(ManagedRow {
                metadata,
                payload: if full { payload } else { Vec::new() },
                backup: row.try_get("backup")?,
            });
        }
        Ok(result)
    }
    pub async fn begin_managed_creation(&self, identity: &str, key: &str) -> Result<()> {
        self.managed_event(Operation::Begin {
            identity: identity.into(),
            key: key.into(),
        })
        .await?;
        Ok(())
    }
    pub async fn register_managed_creation(
        &self,
        identity: &str,
        event: &str,
        key: &str,
        line: &str,
        detail: Value,
        aliases: Vec<String>,
    ) -> Result<()> {
        self.managed_event(Operation::Register {
            identity: identity.into(),
            event: event.into(),
            key: key.into(),
            line: line.into(),
            detail,
            aliases,
        })
        .await?;
        Ok(())
    }
    pub async fn advance_managed(&self, identity: &str, before: Value, after: Value) -> Result<()> {
        if self.advance_snapshot(identity, before, after).await? {
            Ok(())
        } else {
            Err(invalid("行程來源快照已變更，請核對寫入結果。"))
        }
    }

    async fn advance_snapshot(&self, identity: &str, before: Value, after: Value) -> Result<bool> {
        let entries = format!("{}.calendar_managed_events", self.schema);
        let event = before[0][0]
            .as_str()
            .map(str::to_owned)
            .or_else(|| before[0][0].as_i64().map(|id| id.to_string()))
            .ok_or_else(|| invalid("行程快照不完整，未清理。"))?;
        let scope = scope(identity, &event);
        let mut advanced = false;
        let mut tx = self.pool.begin().await?;
        let read = format!(
            "SELECT payload FROM {entries} WHERE identity=$1 AND event_id=$2 AND state='ready' FOR UPDATE"
        );
        let payload: Option<Vec<u8>> = sqlx::query_scalar(&read)
            .bind(&identity)
            .bind(&event)
            .fetch_optional(&mut *tx)
            .await?;
        if let Some(payload) = payload {
            if before[0][0] != after[0][0] {
                return Err(invalid("行程快照的識別碼不一致。"));
            }
            let mut value = self.decode_owned(&scope, &payload)?;
            if normalized(value["detail"].take())? == normalized(before)? {
                value["detail"] = normalized(after)?;
                let write = format!(
                    "UPDATE {entries} SET payload=$3,updated_at=CURRENT_TIMESTAMP WHERE identity=$1 AND event_id=$2"
                );
                sqlx::query(&write)
                    .bind(identity)
                    .bind(event)
                    .bind(self.protected_output(&scope, value)?)
                    .execute(&mut *tx)
                    .await?;
                advanced = true;
            } else {
                let review = format!(
                    "UPDATE {entries} SET state='review' WHERE identity=$1 AND event_id=$2"
                );
                sqlx::query(&review)
                    .bind(identity)
                    .bind(event)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(advanced)
    }

    pub async fn managed_for_keys(&self, identity: &str, keys: Vec<String>) -> Result<Vec<Value>> {
        let unresolved = format!(
            "SELECT EXISTS(SELECT 1 FROM {s}.calendar_managed_events m WHERE identity=$1 AND state IN ('review','deleting')
             AND (source_key=ANY($2) OR EXISTS(SELECT 1 FROM {s}.event_receipts r WHERE r.event_id=m.event_id AND r.key=ANY($2))))",
            s = self.schema
        );
        if sqlx::query_scalar::<_, bool>(&unresolved)
            .bind(identity)
            .bind(&keys)
            .fetch_one(&self.pool)
            .await?
        {
            return Err(invalid("先前管理的行程需要核對。"));
        }
        // The live search supports at most a hundred entries. Never drop a
        // matching historical event silently if multiple aliases join more.
        let rows = self.due_managed(identity, Some(keys), 101, false).await?;
        if rows.len() > 100 {
            return Err(invalid("行程核對數量超過允許範圍。"));
        }
        Ok(rows.into_iter().map(|row| row.metadata).collect())
    }
    /// Recognise historical creation receipts after a fully confirmed manual supersession.
    /// A deletion intent or saved backup alone is insufficient.
    pub async fn verified_replacement(
        &self,
        identity: &str,
        removed: &str,
        visible: Value,
    ) -> Result<bool> {
        let table = format!("{}.calendar_managed_events", self.schema);
        let query = format!(
            "SELECT backup FROM {table} WHERE identity=$1 AND event_id=$2 AND state='deleted' AND backup IS NOT NULL"
        );
        let Some(backup) = sqlx::query_scalar::<_, Vec<u8>>(&query)
            .bind(identity)
            .bind(removed)
            .fetch_optional(&self.pool)
            .await?
        else {
            return Ok(false);
        };
        let proof = self.decode_owned(&scope(identity, removed), &backup)?;
        Ok(proof["contract"] == "manual-supersession-v1"
            && proof["removed"][0][0] == removed
            && proof["removed"][0][2] == identity
            && proof["retained"][0][0] != removed
            && proof["retained"] == normalized(visible)?)
    }
    pub(crate) async fn managed_event(&self, op: Operation) -> Result<Value> {
        let entries = format!("{}.calendar_managed_events", self.schema);
        let intents = format!("{}.calendar_creation_intents", self.schema);
        match op {
            Operation::Begin { identity, key } => {
                let sql = format!(
                    "INSERT INTO {intents}(identity,source_key,state) VALUES($1,$2,'unknown') ON CONFLICT DO NOTHING"
                );
                if sqlx::query(&sql)
                    .bind(identity)
                    .bind(key)
                    .execute(&self.pool)
                    .await?
                    .rows_affected()
                    != 1
                {
                    return Err(invalid("已有行程建立意圖，結果未重新確認，不重送。"));
                }
            }
            Operation::Register {
                identity,
                event,
                key,
                line,
                detail,
                aliases,
            } => {
                let value = json!({"line":line,"detail":normalized(detail)?,"aliases":aliases});
                let payload = self.protected_output(&scope(&identity, &event), value)?;
                let mut tx = self.pool.begin().await?;
                let sql = format!(
                    "UPDATE {intents} SET state='created' WHERE identity=$1 AND source_key=$2 AND state='unknown'"
                );
                if sqlx::query(&sql)
                    .bind(&identity)
                    .bind(&key)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected()
                    != 1
                {
                    return Err(invalid("缺少送出前的建立來源紀錄，未宣稱為系統建立。"));
                }
                let sql = format!(
                    "INSERT INTO {entries}(identity,event_id,source_key,state,payload) VALUES($1,$2,$3,'ready',$4) ON CONFLICT DO NOTHING"
                );
                if sqlx::query(&sql)
                    .bind(identity)
                    .bind(event)
                    .bind(key)
                    .bind(payload)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected()
                    != 1
                {
                    return Err(invalid("行程已有建立來源紀錄，未覆寫。"));
                }
                tx.commit().await?;
            }
            Operation::Advance {
                identity,
                before,
                after,
            } => {
                self.advance_snapshot(&identity, before, after).await?;
            }
            Operation::Due {
                identity,
                keys,
                limit,
            } => {
                // Older host adapters consume the private JSON response with hex ciphertext.
                // Keep that ABI without placing a hex representation in a PostgreSQL jsonb value.
                use std::fmt::Write;
                fn hex(data: &[u8]) -> String {
                    let mut result = String::with_capacity(data.len() * 2);
                    for byte in data {
                        write!(result, "{byte:02x}").expect("writing to a String");
                    }
                    result
                }
                let mut result = Vec::new();
                for row in self.due_managed(&identity, keys, limit, true).await? {
                    let mut value = row.metadata;
                    value["payload"] = json!(hex(&row.payload));
                    value["backup"] = json!(row.backup.as_deref().map(hex));
                    result.push(value);
                }
                return Ok(Value::Array(result));
            }
            Operation::Managed { event } => {
                let select = format!("SELECT EXISTS(SELECT 1 FROM {entries} WHERE event_id=$1)");
                return Ok(json!(
                    sqlx::query_scalar::<_, bool>(&select)
                        .bind(event)
                        .fetch_one(&self.pool)
                        .await?
                ));
            }
            Operation::Unresolved { identity } => {
                let select = format!(
                    "SELECT EXISTS(SELECT 1 FROM {intents} WHERE identity=$1 AND state='unknown')"
                );
                return Ok(json!(
                    sqlx::query_scalar::<_, bool>(&select)
                        .bind(identity)
                        .fetch_one(&self.pool)
                        .await?
                ));
            }
            Operation::Attention { identity } => {
                let select = format!(
                    "SELECT count(*) FROM {entries} WHERE identity=$1 AND state IN ('review','deleting')"
                );
                return Ok(json!(
                    sqlx::query_scalar::<_, i64>(&select)
                        .bind(identity)
                        .fetch_one(&self.pool)
                        .await?
                ));
            }
            Operation::State {
                identity,
                event,
                state,
            } => {
                if !matches!(state.as_str(), "ready" | "review" | "deleting" | "deleted") {
                    return Err(invalid("Invalid calendar cleanup state"));
                }
                let update = format!(
                    "UPDATE {entries} SET state=$3,next_check=extract(epoch FROM clock_timestamp())+3600,updated_at=CURRENT_TIMESTAMP WHERE identity=$1 AND event_id=$2"
                );
                sqlx::query(&update)
                    .bind(identity)
                    .bind(event)
                    .bind(state)
                    .execute(&self.pool)
                    .await?;
            }
            Operation::Backup {
                identity,
                event,
                value,
            } => {
                let scope = scope(&identity, &event);
                let encrypted = self.protected_output(&scope, value.clone())?;
                if self.decode_owned(&scope, &encrypted)? != value {
                    return Err(invalid("行程備份驗證失敗，未清理。"));
                }
                let mut tx = self.pool.begin().await?;
                let sql = format!(
                    "UPDATE {entries} SET backup=$3 WHERE identity=$1 AND event_id=$2 AND state='ready' RETURNING backup"
                );
                let read: Option<Vec<u8>> = sqlx::query_scalar(&sql)
                    .bind(identity)
                    .bind(event)
                    .bind(encrypted)
                    .fetch_optional(&mut *tx)
                    .await?;
                if read
                    .as_deref()
                    .map(|p| self.decode_owned(&scope, p))
                    .transpose()?
                    .as_ref()
                    != Some(&value)
                {
                    return Err(invalid("行程備份無法持久保存，未清理。"));
                }
                tx.commit().await?;
            }
        }
        Ok(Value::Null)
    }
}
