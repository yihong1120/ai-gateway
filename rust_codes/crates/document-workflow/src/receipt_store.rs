//! Worker and publisher operations on the original v12 encrypted output journal.
use crate::publish::WRITE;
use crate::{Result, catalog::OutputCatalog, invalid, receipts::OutputReceipt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(feature = "python")]
use serde_json::json;
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize)]
pub struct Claim {
    pub record: OutputReceipt,
    token: String,
}

#[derive(Deserialize)]
pub struct Proof {
    pub outcome: String,
    pub reason: Option<String>,
    pub proof: Value,
}

#[cfg(feature = "python")]
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Operation {
    Get {
        owner: String,
        id: String,
    },
    Begin {
        record: OutputReceipt,
    },
    Mark {
        record: OutputReceipt,
        state: String,
    },
    List {
        owner: String,
        state: Option<String>,
        limit: u16,
    },
    ReviewStatus {
        owner: String,
        id: String,
    },
    Reviews {
        owner: String,
        id: String,
        limit: u16,
    },
    RecordReview {
        record: OutputReceipt,
        actor: String,
        method: String,
        outcome: String,
        note: String,
        proof: Value,
    },
    ForJobs {
        owner: String,
        jobs: Vec<String>,
    },
    RequestDelete {
        record: OutputReceipt,
        path: String,
    },
    FinishDelete {
        record: OutputReceipt,
    },
    ClaimReviews {
        limit: u16,
    },
    RenewReview {
        claim: Claim,
    },
    ResolveReview {
        claim: Claim,
        state: String,
        verification: Option<Proof>,
    },
    FinishReview {
        claim: Claim,
        published: bool,
    },
}
const DELETE: &[&str] = &["deleting", "delete_unknown"];

impl OutputCatalog {
    #[cfg(feature = "python")]
    async fn delete_output(
        &self,
        record: OutputReceipt,
        path: Option<String>,
    ) -> Result<Option<OutputReceipt>> {
        let table = format!("{}.clarification_outputs", self.schema);
        let mut tx = self.pool.begin().await?;
        let row = if let Some(path) = path {
            let sql = format!(
                "SELECT * FROM {table} WHERE id=$1 AND owner=$2 AND revision=$3 AND state IN ('writing','unknown','stored','deleting','delete_unknown') FOR UPDATE"
            );
            let current = sqlx::query(&sql)
                .bind(&record.id)
                .bind(&record.owner)
                .bind(record.revision)
                .fetch_optional(&mut *tx)
                .await?;
            let Some(mut current) = self.optional_output(current)? else {
                return Ok(None);
            };
            current.require_same(&record)?;
            current.path = Some(path);
            let protected =
                self.protected_output(&record.owner, serde_json::to_value(&current)?)?;
            let sql=format!("UPDATE {table} SET state='deleting',payload=$4,revision=revision+1,updated=extract(epoch from clock_timestamp()),
                next_review=extract(epoch from clock_timestamp())+30,projection_pending=(job_id IS NOT NULL),review_token=NULL,review_until=0,
                review_required=FALSE,mismatch_count=0 WHERE id=$1 AND owner=$2 AND revision=$3
                AND state IN ('writing','unknown','stored','deleting','delete_unknown') RETURNING *");
            sqlx::query(&sql)
                .bind(&record.id)
                .bind(&record.owner)
                .bind(record.revision)
                .bind(protected)
                .fetch_optional(&mut *tx)
                .await?
        } else {
            let sql=format!("UPDATE {table} SET state='deleted',revision=revision+1,updated=extract(epoch from clock_timestamp()),
                projection_pending=(job_id IS NOT NULL),next_review=0 WHERE id=$1 AND owner=$2 AND revision=$3
                AND state IN ('deleting','delete_unknown') RETURNING *");
            sqlx::query(&sql)
                .bind(&record.id)
                .bind(&record.owner)
                .bind(record.revision)
                .fetch_optional(&mut *tx)
                .await?
        };
        let value = self.optional_output(row)?;
        tx.commit().await?;
        Ok(value)
    }

    pub async fn owns_output_job(&self, owner: &str, id: &str) -> Result<bool> {
        let s = &self.schema;
        Ok(sqlx::query_scalar(&format!("SELECT EXISTS(SELECT 1 FROM {s}.tasks WHERE owner=$1 AND id=$2 UNION ALL SELECT 1 FROM {s}.native_manual_jobs WHERE owner=$1 AND id=$2)"))
            .bind(owner).bind(id).fetch_one(&self.pool).await?)
    }

    pub async fn claim_output_reviews(&self, limit: u16) -> Result<Vec<Claim>> {
        if !(1..=100).contains(&limit) {
            return Err(invalid("Output review batch must be 1–100."));
        }
        let table = format!("{}.clarification_outputs", self.schema);
        let sql=format!("WITH due AS (SELECT id FROM {table}
            WHERE next_review<=extract(epoch from statement_timestamp()) AND review_until<=extract(epoch from statement_timestamp())
            AND ((NOT review_required AND state IN ('writing','unknown','deleting','delete_unknown')) OR projection_pending)
            ORDER BY next_review,updated,id LIMIT $1 FOR UPDATE SKIP LOCKED)
            UPDATE {table} o SET review_until=extract(epoch from statement_timestamp())+60,review_token=$2
            FROM due WHERE o.id=due.id RETURNING o.*");
        let token = Uuid::new_v4().to_string();
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query(&sql)
            .bind(i64::from(limit))
            .bind(&token)
            .fetch_all(&mut *tx)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(Claim {
                record: self.output_receipt(&row)?,
                token: token.clone(),
            })
        }
        tx.commit().await?;
        Ok(out)
    }

    pub async fn resolve_output(
        &self,
        claim: Claim,
        state: &str,
        verification: Option<Proof>,
    ) -> Result<Option<Claim>> {
        let r = &claim.record;
        if !(WRITE.contains(&r.state.as_str()) && matches!(state, "stored" | "unknown")
            || DELETE.contains(&r.state.as_str()) && matches!(state, "deleted" | "delete_unknown"))
        {
            return Err(invalid("Invalid read-only review transition."));
        }
        let proof = verification
            .as_ref()
            .map(|v| self.protected_output(&r.owner, v.proof.clone()))
            .transpose()?;
        let sql=format!("UPDATE {}.clarification_outputs SET state=$5,revision=revision+1,updated=extract(epoch from clock_timestamp()),
            projection_pending=(projection_pending OR (job_id IS NOT NULL AND $5 IN ('stored','deleted'))),
            review_outcome=$6,review_reason=$7,review_evidence=$8,mismatch_count=CASE WHEN $6='mismatch' THEN mismatch_count+1 ELSE 0 END,
            review_required=(coalesce($6='mismatch',FALSE) AND mismatch_count+1>=3)
            WHERE id=$1 AND owner=$2 AND revision=$3 AND review_token=$4 AND review_until>extract(epoch from clock_timestamp()) RETURNING *",self.schema);
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(&sql)
            .bind(&r.id)
            .bind(&r.owner)
            .bind(r.revision)
            .bind(&claim.token)
            .bind(state)
            .bind(verification.as_ref().map(|v| &v.outcome))
            .bind(verification.as_ref().and_then(|v| v.reason.as_ref()))
            .bind(proof)
            .fetch_optional(&mut *tx)
            .await?;
        let result = self.optional_output(row)?.map(|record| Claim {
            record,
            token: claim.token,
        });
        tx.commit().await?;
        Ok(result)
    }

    pub async fn finish_output_review(
        &self,
        claim: Claim,
        published: Option<bool>,
    ) -> Result<bool> {
        let r = &claim.record;
        let check = "WHERE id=$1 AND owner=$2 AND revision=$3 AND review_token=$4 AND review_until>extract(epoch from clock_timestamp())";
        let table = format!("{}.clarification_outputs", self.schema);
        let retry = "((NOT review_required AND state IN ('writing','unknown','deleting','delete_unknown')) OR (projection_pending AND NOT $5))";
        let sql = if published.is_some() {
            format!("UPDATE {table} SET projection_pending=(projection_pending AND NOT $5),review_token=NULL,review_until=0,
            next_review=CASE WHEN {retry} THEN extract(epoch from clock_timestamp())+least(300,power(2,least(review_failures+1,9))) ELSE 0 END,
            review_failures=CASE WHEN {retry} THEN review_failures+1 ELSE 0 END {check}")
        } else {
            format!(
                "UPDATE {table} SET review_until=extract(epoch from clock_timestamp())+60 {check}"
            )
        };
        let mut query = sqlx::query(&sql)
            .bind(&r.id)
            .bind(&r.owner)
            .bind(r.revision)
            .bind(&claim.token);
        if let Some(published) = published {
            query = query.bind(published)
        }
        Ok(query.execute(&self.pool).await?.rows_affected() == 1)
    }

    #[cfg(feature = "python")]
    pub(crate) async fn receipt_op(&self, op: Operation) -> Result<Value> {
        use Operation::*;
        Ok(match op {
            Get { owner, id } => json!(self.optional_output(self.output_row(&owner, &id).await?)?),
            Begin { record } => json!(self.begin_output(&record).await?),
            Mark { record, state } => json!(self.mark_output(&record, &state).await?),
            List {
                owner,
                state,
                limit,
            } => json!(self.list_receipts(&owner, state.as_deref(), limit).await?),
            ReviewStatus { owner, id } => json!(
                self.output_row(&owner, &id)
                    .await?
                    .as_ref()
                    .map(|r| self.review_status(&owner, r))
                    .transpose()?
            ),
            Reviews { owner, id, limit } => json!(self.output_reviews(&owner, &id, limit).await?),
            RecordReview {
                record,
                actor,
                method,
                outcome,
                note,
                proof,
            } => json!(
                self.record_review(&record, &actor, &method, &outcome, &note, &proof)
                    .await?
            ),
            ForJobs { owner, jobs } => {
                let sql = format!(
                    "SELECT * FROM {}.clarification_outputs WHERE owner=$1 AND job_id=ANY($2)
                AND state IN ('stored','deleting','delete_unknown','deleted')",
                    self.schema
                );
                let rows = sqlx::query(&sql)
                    .bind(owner)
                    .bind(jobs)
                    .fetch_all(&self.pool)
                    .await?;
                json!(
                    rows.iter()
                        .map(|r| self.output_receipt(r))
                        .collect::<Result<Vec<_>>>()?
                )
            }
            RequestDelete { record, path } => json!(self.delete_output(record, Some(path)).await?),
            FinishDelete { record } => json!(self.delete_output(record, None).await?),
            ClaimReviews { limit } => json!(self.claim_output_reviews(limit).await?),
            RenewReview { claim } => json!(self.finish_output_review(claim, None).await?),
            ResolveReview {
                claim,
                state,
                verification,
            } => json!(self.resolve_output(claim, &state, verification).await?),
            FinishReview { claim, published } => {
                json!(self.finish_output_review(claim, Some(published)).await?)
            }
        })
    }
}
