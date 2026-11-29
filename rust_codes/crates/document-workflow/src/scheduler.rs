//! Hourly EIP scheduler. Keep the canonical database lease on the connection
//! that claims work and recovers interrupted tasks.
use crate::{Result, catalog::OutputCatalog, invalid};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Row};
use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize)]
pub struct Claim {
    pub owner: String,
    pub generation: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Completion {
    pub owner: String,
    pub generation: String,
    pub error_type: Option<String>,
}

pub struct Scheduler {
    catalog: OutputCatalog,
    lease: PgConnection,
    slots: usize,
    discovery_only: bool,
    running: HashMap<String, String>,
}

impl Scheduler {
    pub async fn acquire(catalog: OutputCatalog, slots: usize) -> Result<Option<Self>> {
        let mut scheduler = Self::acquire_lease(catalog, slots, false).await?;
        if let Some(active) = &mut scheduler {
            active.recover().await?;
        }
        Ok(scheduler)
    }

    /// A scanner uses the same exclusive lease as the full executor, but has
    /// no authority to recover or advance interrupted execution phases.
    pub async fn acquire_for_scan(catalog: OutputCatalog, slots: usize) -> Result<Option<Self>> {
        Self::acquire_lease(catalog, slots, true).await
    }

    async fn acquire_lease(
        catalog: OutputCatalog,
        slots: usize,
        discovery_only: bool,
    ) -> Result<Option<Self>> {
        if !(1..=32).contains(&slots) {
            return Err(invalid("Invalid EIP scheduler concurrency."));
        }
        let mut lease = catalog.pool.acquire().await?.detach();
        sqlx::query("SET statement_timeout = 5000")
            .execute(&mut lease)
            .await?;
        let acquired: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1,0))")
                .bind(format!("{}:workflow_scheduler", catalog.schema))
                .fetch_one(&mut lease)
                .await?;
        if !acquired {
            return Ok(None);
        }
        Ok(Some(Self {
            catalog,
            lease,
            slots,
            discovery_only,
            running: HashMap::new(),
        }))
    }

    async fn recover(&mut self) -> Result<()> {
        let tasks = format!("{}.tasks", self.catalog.schema);
        let mut tx = self.lease.begin().await?;
        let rows = sqlx::query(&format!("UPDATE {tasks} SET phase='needs_review',retry_at=0 WHERE phase IN ('downloading','processing','importing','assigning_projects','attaching') OR (retry_at>0 AND phase IN ('discovered','downloaded','converted')) RETURNING id,owner,payload"))
            .fetch_all(&mut *tx).await?;
        for row in rows {
            let owner: &str = row.try_get("owner")?;
            let mut payload = self.catalog.decode_owned(owner, row.try_get("payload")?)?;
            let obj = payload
                .as_object_mut()
                .ok_or_else(|| invalid("Invalid EIP task record."))?;
            obj.insert(
                "notice".into(),
                Value::String(
                    "先前執行中斷或屬於舊的失敗續跑佇列，已停止自動處理；請人工核對。".into(),
                ),
            );
            let encrypted = self
                .catalog
                .cipher
                .encrypt(&serde_json::to_vec(
                    &json!({"owner":owner,"value":payload}),
                )?)
                .into_bytes();
            sqlx::query(&format!(
                "UPDATE {tasks} SET payload=$1 WHERE id=$2 AND owner=$3"
            ))
            .bind(encrypted)
            .bind(row.try_get::<&str, _>("id")?)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn claim(&mut self) -> Result<Vec<Claim>> {
        sqlx::query("SELECT 1").execute(&mut self.lease).await?;
        let free = self.slots - self.running.len();
        if free == 0 {
            return Ok(Vec::new());
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
        let accounts = format!("{}.accounts", self.catalog.schema);
        let mut tx = self.lease.begin().await?;
        let rows: Vec<(String,String)> = sqlx::query_as(&format!("SELECT owner,generation FROM {accounts} WHERE enabled AND next_run<=$1 AND NOT(owner=ANY($2)) ORDER BY next_run,owner LIMIT $3 FOR UPDATE SKIP LOCKED"))
            .bind(now).bind(self.running.keys().collect::<Vec<_>>()).bind(free as i64).fetch_all(&mut *tx).await?;
        let owners = rows.iter().map(|(owner, _)| owner).collect::<Vec<_>>();
        sqlx::query(&format!(
            "UPDATE {accounts} SET next_run=CASE WHEN $4 THEN next_run ELSE $1 END,last_run=$2,message=$5 WHERE owner=ANY($3)"
        ))
        .bind(now + 3600.0)
        .bind(now)
        .bind(owners)
        .bind(self.discovery_only)
        .bind(if self.discovery_only { "正在掃描文件匣" } else { "執行中" })
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        for (owner, generation) in &rows {
            self.running.insert(owner.clone(), generation.clone());
        }
        Ok(rows
            .into_iter()
            .map(|(owner, generation)| Claim { owner, generation })
            .collect())
    }

    /// A closed process leaves a discovery claim due. Only an acknowledged
    /// scan schedules the next poll. No external model or calendar write is replayed.
    #[cfg(feature = "discovery")]
    pub async fn finish_scan(
        &mut self,
        claim: Claim,
        snapshot: Option<crate::discovery::FolderSnapshot>,
    ) -> Result<bool> {
        if !self.discovery_only || self.running.get(&claim.owner) != Some(&claim.generation) {
            return Err(invalid("Invalid EIP scan completion."));
        }
        let accounts = format!("{}.accounts", self.catalog.schema);
        let mut tx = self.lease.begin().await?;
        let active = sqlx::query_scalar::<_, bool>(&format!(
            "SELECT enabled FROM {accounts} WHERE owner=$1 AND generation=$2 FOR UPDATE"
        ))
        .bind(&claim.owner)
        .bind(&claim.generation)
        .fetch_optional(&mut *tx)
        .await?;
        if active != Some(true) {
            tx.rollback().await?;
            self.running.remove(&claim.owner);
            return Ok(false);
        }
        let mut counts = None;
        if let Some(scan) = snapshot {
            if scan.owner != claim.owner || scan.generation != claim.generation {
                return Err(invalid("EIP scan does not match its claim."));
            }
            let mut savepoint = sqlx::Acquire::begin(&mut tx).await?;
            let write = self
                .catalog
                .write_snapshot(
                    &mut savepoint,
                    &scan.owner,
                    &scan.identity,
                    &scan.generation,
                    &scan.documents,
                )
                .await;
            match write {
                Ok(created) => {
                    savepoint.commit().await?;
                    counts = Some((scan.documents.len(), created));
                }
                Err(_) => savepoint.rollback().await?,
            }
        }
        let message = match counts {
            Some((observed, created)) => {
                format!("已掃描 {observed} 份公文，新增 {created} 筆待處理紀錄。")
            }
            None => "本輪文件匣掃描失敗，下一輪將重新檢查。".into(),
        };
        sqlx::query(&format!(
            "UPDATE {accounts}
            SET message=$1, failures=CASE WHEN $4 THEN failures+1 ELSE 0 END,
                next_run=extract(epoch from clock_timestamp())+3600
            WHERE owner=$2 AND generation=$3 AND enabled"
        ))
        .bind(message)
        .bind(&claim.owner)
        .bind(&claim.generation)
        .bind(counts.is_none())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.running.remove(&claim.owner);
        Ok(counts.is_some())
    }

    /// Prove that this connection still owns the scheduler lock and the claimed account.
    #[cfg(feature = "discovery")]
    pub async fn active_delivery_claim(&mut self, claim: &Claim) -> Result<bool> {
        if self.discovery_only || self.running.get(&claim.owner) != Some(&claim.generation) {
            return Ok(false);
        }
        let sql = format!("SELECT EXISTS(SELECT FROM {}.accounts WHERE owner=$1 AND generation=$2 AND enabled)
            AND EXISTS(SELECT FROM pg_locks WHERE pid=pg_backend_pid() AND locktype='advisory' AND granted
            AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND objsubid=1
            AND classid::bigint=(hashtextextended($3,0)>>32 & 4294967295)
            AND objid::bigint=(hashtextextended($3,0) & 4294967295))", self.catalog.schema);
        Ok(sqlx::query_scalar(&sql)
            .bind(&claim.owner)
            .bind(&claim.generation)
            .bind(format!("{}:workflow_scheduler", self.catalog.schema))
            .fetch_one(&mut self.lease)
            .await?)
    }

    /// Only admit documents observed under this account and scheduler lease.
    #[cfg(feature = "discovery")]
    pub async fn admit_delivery(
        &mut self,
        claim: &Claim,
        scan: crate::discovery::FolderSnapshot,
    ) -> Result<(i32, Vec<String>)> {
        if self.discovery_only
            || self.running.get(&claim.owner) != Some(&claim.generation)
            || scan.owner != claim.owner
            || scan.generation != claim.generation
        {
            return Err(invalid("Invalid EIP delivery claim."));
        }
        let mut tx = self.lease.begin().await?;
        self.catalog
            .write_snapshot(
                &mut tx,
                &scan.owner,
                &scan.identity,
                &scan.generation,
                &scan.documents,
            )
            .await?;
        let visible = scan
            .documents
            .iter()
            .filter_map(|d| d["id"].as_str())
            .collect::<Vec<_>>();
        let tasks = sqlx::query_scalar(&format!("SELECT id FROM {}.tasks WHERE owner=$1 AND identity=$2 AND document_id=ANY($3) AND phase='discovered' AND retry_at=0 ORDER BY updated,id LIMIT 10", self.catalog.schema))
            .bind(&scan.owner).bind(&scan.identity).bind(visible).fetch_all(&mut *tx).await?;
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok((pid, tasks))
    }

    #[cfg(feature = "discovery")]
    pub async fn finish_delivery(&mut self, done: Completion) -> Result<()> {
        if self.running.get(&done.owner) != Some(&done.generation) {
            return Err(invalid("Invalid delivery completion."));
        }
        if done.error_type.is_none() {
            sqlx::query(&format!("UPDATE {}.accounts SET message=$1, failures=0 WHERE owner=$2 AND generation=$3 AND enabled", self.catalog.schema))
                .bind("本輪已完成，請查看各公文處理結果。").bind(&done.owner).bind(&done.generation).execute(&mut self.lease).await?;
        }
        self.complete(done).await
    }

    pub async fn complete(&mut self, done: Completion) -> Result<()> {
        if self.running.get(&done.owner) != Some(&done.generation) {
            return Err(invalid("Invalid EIP completion."));
        }
        if let Some(reason) = done.error_type {
            if reason.is_empty()
                || reason.len() > 128
                || !reason
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
            {
                return Err(invalid("Invalid EIP failure code."));
            }
            let accounts = format!("{}.accounts", self.catalog.schema);
            sqlx::query(&format!("UPDATE {accounts} SET message=$1, failures=failures+1 WHERE owner=$2 AND generation=$3 AND enabled"))
                .bind(format!("本輪已中止（{reason}）；失敗文件不自動重試。")).bind(&done.owner).bind(&done.generation).execute(&mut self.lease).await?;
        }
        self.running.remove(&done.owner);
        Ok(())
    }
}
