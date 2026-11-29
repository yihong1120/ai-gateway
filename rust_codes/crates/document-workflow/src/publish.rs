//! Reserve a stable output before any storage-provider call, then acknowledge its verified bytes.
use crate::{Result, catalog::OutputCatalog, invalid, receipts::OutputReceipt};
use serde_json::{Value, json};
use sqlx::postgres::PgRow;
pub(crate) const WRITE: &[&str] = &["writing", "unknown"];
impl OutputCatalog {
    pub(crate) fn protected_output(&self, owner: &str, value: Value) -> Result<Vec<u8>> {
        Ok(self
            .cipher
            .encrypt(&serde_json::to_vec(&json!({"owner":owner,"value":value}))?)
            .into_bytes())
    }
    pub(crate) fn optional_output(&self, row: Option<PgRow>) -> Result<Option<OutputReceipt>> {
        row.as_ref().map(|r| self.output_receipt(r)).transpose()
    }
    #[cfg(feature = "python")]
    pub(crate) async fn output_row(&self, owner: &str, id: &str) -> Result<Option<PgRow>> {
        let sql = format!(
            "SELECT * FROM {}.clarification_outputs WHERE id=$1 AND owner=$2",
            self.schema
        );
        Ok(sqlx::query(&sql)
            .bind(id)
            .bind(owner)
            .fetch_optional(&self.pool)
            .await?)
    }

    pub async fn begin_output(&self, record: &OutputReceipt) -> Result<(OutputReceipt, bool)> {
        let table = format!("{}.clarification_outputs", self.schema);
        let data = self.protected_output(&record.owner, serde_json::to_value(record)?)?;
        let sql=format!("INSERT INTO {table} AS current (id,owner,state,payload,updated,job_id,kind,next_review)
            VALUES($1,$2,'writing',$3,extract(epoch from clock_timestamp()),$4,$5,extract(epoch from clock_timestamp())+30)
            ON CONFLICT(id) DO UPDATE SET state='writing',payload=excluded.payload,updated=excluded.updated,
            job_id=excluded.job_id,kind=excluded.kind,revision=current.revision+1,next_review=excluded.next_review,
            review_until=0,review_token=NULL,review_failures=0,projection_pending=FALSE,review_required=FALSE,
            review_outcome=NULL,review_reason=NULL,mismatch_count=0
            WHERE current.owner=excluded.owner AND current.state='not_written' RETURNING *");
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(&sql)
            .bind(&record.id)
            .bind(&record.owner)
            .bind(data)
            .bind(&record.job)
            .bind(&record.kind)
            .fetch_optional(&mut *tx)
            .await?;
        let started = row.is_some();
        let row = match row {
            Some(v) => v,
            None => sqlx::query(&format!("SELECT * FROM {table} WHERE id=$1 AND owner=$2"))
                .bind(&record.id)
                .bind(&record.owner)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| invalid("Output receipt ownership mismatch."))?,
        };
        let current = self.output_receipt(&row)?;
        tx.commit().await?;
        Ok((current, started))
    }

    pub async fn mark_output(
        &self,
        record: &OutputReceipt,
        state: &str,
    ) -> Result<Option<OutputReceipt>> {
        if !matches!(state, "stored" | "not_written" | "unknown") {
            return Err(invalid("Invalid output transition."));
        }
        let table = format!("{}.clarification_outputs", self.schema);
        let mut tx = self.pool.begin().await?;
        let sql = format!("SELECT * FROM {table} WHERE id=$1 AND owner=$2 FOR UPDATE");
        let existing = self.optional_output(
            sqlx::query(&sql)
                .bind(&record.id)
                .bind(&record.owner)
                .fetch_optional(&mut *tx)
                .await?,
        )?;
        let Some(existing) = existing else {
            return Ok(None);
        };
        existing.require_same(record)?;
        if existing.revision != record.revision || !WRITE.contains(&existing.state.as_str()) {
            return Ok(Some(existing));
        }
        let sql=format!("UPDATE {table} SET state=$1,updated=extract(epoch from clock_timestamp()),revision=revision+1,
            projection_pending=(job_id IS NOT NULL AND $1='stored'),review_required=CASE WHEN $1='stored' THEN FALSE ELSE review_required END,
            next_review=CASE WHEN $1='stored' THEN 0 ELSE extract(epoch from clock_timestamp())+30 END
            WHERE id=$2 AND owner=$3 AND revision=$4 AND state IN ('writing','unknown') RETURNING *");
        let row = sqlx::query(&sql)
            .bind(state)
            .bind(&record.id)
            .bind(&record.owner)
            .bind(record.revision)
            .fetch_one(&mut *tx)
            .await?;
        let updated = self.output_receipt(&row)?;
        tx.commit().await?;
        Ok(Some(updated))
    }
}
