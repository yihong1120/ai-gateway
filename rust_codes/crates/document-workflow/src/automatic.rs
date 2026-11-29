//! Fence automatic task checkpoints against both the live opt-in generation
//! and the task's previous persisted phase.
use crate::{Result, catalog::OutputCatalog, invalid};
use serde_json::{Value, json};
use sqlx::Row;

#[derive(Clone)]
pub struct AutomaticRecord {
    db: OutputCatalog,
    owner: String,
    identity: String,
    generation: String,
    task: String,
    phase: String,
}

impl AutomaticRecord {
    pub async fn load(
        db: OutputCatalog,
        owner: String,
        generation: String,
        task: String,
        phase: &str,
    ) -> Result<(Self, String, Value)> {
        let query = format!(
            "SELECT t.document_id,t.identity,t.payload FROM {}.tasks t JOIN {}.accounts a ON a.owner=t.owner AND a.identity=t.identity WHERE t.id=$1 AND t.owner=$2 AND a.generation=$3 AND a.enabled AND t.phase=$4 AND t.retry_at=0",
            db.schema, db.schema
        );
        let row = sqlx::query(&query)
            .bind(&task)
            .bind(&owner)
            .bind(&generation)
            .bind(phase)
            .fetch_optional(&db.pool)
            .await?
            .ok_or_else(|| invalid("EIP task is no longer eligible."))?;
        let document_id = row.try_get("document_id")?;
        let payload = db.decode_owned(&owner, row.try_get("payload")?)?;
        if !payload.is_object() {
            return Err(invalid("Invalid task payload."));
        }
        let record = Self {
            db,
            owner,
            identity: row.try_get("identity")?,
            generation,
            task,
            phase: phase.to_owned(),
        };
        Ok((record, document_id, payload))
    }

    pub fn tracking_enabled(&self) -> bool {
        crate::tracking_enabled(
            &self.owner,
            &self.identity,
            &std::env::var("EIP_TRACKING_REMINDER_ACCOUNTS").unwrap_or_default(),
        )
    }

    pub async fn attach_renamed_pdf(&self) -> Result<bool> {
        sqlx::query_scalar(&format!("SELECT calendar_attach_renamed_pdf FROM {}.accounts WHERE owner=$1 AND identity=$2 AND generation=$3 AND enabled", self.db.schema))
            .bind(&self.owner).bind(&self.identity).bind(&self.generation).fetch_optional(&self.db.pool).await?
            .ok_or_else(|| invalid("EIP binding changed."))
    }

    /// Fence each external effect against the scheduler session and the current consent.
    pub async fn delivery_active(&self, pid: i32) -> Result<()> {
        self.check_active(&mut *self.db.pool.acquire().await?, pid)
            .await
    }

    async fn check_active(&self, db: &mut sqlx::PgConnection, pid: i32) -> Result<()> {
        let schema = &self.db.schema;
        let active: bool = sqlx::query_scalar(&format!("SELECT EXISTS (SELECT FROM {schema}.accounts a JOIN {schema}.tasks t ON t.owner=a.owner AND t.identity=a.identity WHERE a.owner=$1 AND a.generation=$2 AND a.enabled AND t.id=$3 AND t.phase=$4)
            AND EXISTS(SELECT FROM pg_locks WHERE locktype='advisory' AND granted AND pid=$5 AND objsubid=1 AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND classid::bigint=(hashtextextended($6,0)>>32 & 4294967295) AND objid::bigint=(hashtextextended($6,0) & 4294967295))"))
            .bind(&self.owner).bind(&self.generation).bind(&self.task).bind(&self.phase).bind(pid)
            .bind(format!("{schema}:workflow_scheduler")).fetch_one(db).await?;
        if !active {
            return Err(invalid("EIP delivery claim expired."));
        }
        Ok(())
    }

    pub async fn checkpoint(&mut self, next: &str, payload: &Value) -> Result<()> {
        self.save(next, payload, None).await
    }

    pub async fn checkpoint_delivery(
        &mut self,
        pid: i32,
        next: &str,
        payload: &Value,
    ) -> Result<()> {
        self.save(next, payload, Some(pid)).await
    }

    async fn save(&mut self, next: &str, payload: &Value, lease: Option<i32>) -> Result<()> {
        let mut tx = self.db.pool.begin().await?;
        let schema = &self.db.schema;
        let allowed:Option<i32>=sqlx::query_scalar(&format!("SELECT 1 FROM {schema}.accounts WHERE owner=$1 AND identity=$2 AND generation=$3 AND enabled FOR SHARE"))
            .bind(&self.owner).bind(&self.identity).bind(&self.generation).fetch_optional(&mut *tx).await?;
        if allowed.is_none() {
            return Err(invalid("EIP binding has changed."));
        }
        if let Some(pid) = lease {
            // Lock before checking the lease so a successor's recovery cannot pass this task mid-write.
            sqlx::query(&format!(
                "SELECT id FROM {schema}.tasks WHERE id=$1 AND owner=$2 AND phase=$3 FOR UPDATE"
            ))
            .bind(&self.task)
            .bind(&self.owner)
            .bind(&self.phase)
            .fetch_one(&mut *tx)
            .await?;
            self.check_active(&mut tx, pid).await?;
        }
        let data = self
            .db
            .cipher
            .encrypt(&serde_json::to_vec(
                &json!({"owner":self.owner,"value":payload}),
            )?)
            .into_bytes();
        let updated:Option<f64>=sqlx::query_scalar(&format!("UPDATE {schema}.tasks SET payload=$1,phase=$2,updated=extract(epoch from clock_timestamp()),retry_at=0 WHERE id=$3 AND owner=$4 AND identity=$5 AND phase=$6 RETURNING updated"))
            .bind(data).bind(next).bind(&self.task).bind(&self.owner).bind(&self.identity).bind(&self.phase).fetch_optional(&mut *tx).await?;
        let time = updated.ok_or_else(|| invalid("EIP task is no longer eligible."))?;
        sqlx::query(&format!("INSERT INTO {schema}.task_timeline(task_id,last_processed_at) VALUES ($1,$2) ON CONFLICT(task_id) DO UPDATE SET last_processed_at=excluded.last_processed_at"))
            .bind(&self.task).bind(time).execute(&mut *tx).await?;
        tx.commit().await?;
        self.phase = next.to_owned();
        Ok(())
    }
}
