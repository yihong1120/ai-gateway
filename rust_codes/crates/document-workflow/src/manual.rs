//! Durable manual workflow state, alongside the installed EIP version-12 tables.
use crate::{Result, catalog::OutputCatalog, invalid};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Row};
use uuid::Uuid;

#[derive(Clone)]
pub struct ManualJobs {
    store: OutputCatalog,
    run: String,
}
pub struct ServiceLease {
    _connection: PgConnection,
}

fn encrypt(store: &OutputCatalog, owner: &str, value: &Value) -> Result<Vec<u8>> {
    Ok(store
        .cipher
        .encrypt(&serde_json::to_vec(&json!({"owner":owner,"value":value}))?)
        .into_bytes())
}

impl ManualJobs {
    /// Only the active service may admit work. Recover interrupted calls for review,
    /// without repeating an uploaded file, model invocation or external write.
    pub async fn start(store: OutputCatalog) -> Result<(Self, ServiceLease)> {
        let mut lock = store.pool.acquire().await?.detach();
        let held: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1,0))")
            .bind(format!("{}:rust_manual_worker", store.schema))
            .fetch_one(&mut lock)
            .await?;
        if !held {
            return Err(invalid("Another manual document worker is running."));
        }
        let run = Uuid::new_v4().to_string();
        let schema = &store.schema;
        let mut tx = lock.begin().await?;
        sqlx::raw_sql(&format!("CREATE TABLE IF NOT EXISTS {schema}.native_manual_handles(id text PRIMARY KEY,owner text NOT NULL,generation text NOT NULL,kind text NOT NULL,payload bytea NOT NULL,expires double precision NOT NULL);
          CREATE INDEX IF NOT EXISTS native_manual_handles_owner ON {schema}.native_manual_handles(owner,generation,kind);
          CREATE TABLE IF NOT EXISTS {schema}.native_manual_jobs(id text PRIMARY KEY,owner text NOT NULL,generation text NOT NULL,run text NOT NULL, status text NOT NULL,plan bytea NOT NULL,result bytea NOT NULL,created double precision NOT NULL,expires double precision NOT NULL);
          CREATE INDEX IF NOT EXISTS native_manual_jobs_owner ON {schema}.native_manual_jobs(owner,created);
          CREATE UNIQUE INDEX IF NOT EXISTS native_manual_jobs_active_owner ON {schema}.native_manual_jobs(owner) WHERE status IN ('queued','running');
          CREATE TABLE IF NOT EXISTS {schema}.native_manual_worker(singleton boolean PRIMARY KEY CHECK(singleton),run text NOT NULL);")).execute(&mut *tx).await?;
        sqlx::query(&format!("INSERT INTO {schema}.native_manual_worker VALUES(TRUE,$1) ON CONFLICT(singleton) DO UPDATE SET run=excluded.run")).bind(&run).execute(&mut *tx).await?;
        let rows=sqlx::query(&format!("SELECT id,owner,result FROM {schema}.native_manual_jobs WHERE status IN ('queued','running') FOR UPDATE")).fetch_all(&mut *tx).await?;
        for row in rows {
            let owner: String = row.try_get("owner")?;
            let mut result = store.decode_owned(&owner, row.try_get("result")?)?;
            let job: String = row.try_get("id")?;
            if let Some(outputs) = store
                .files_for_jobs(&owner, std::slice::from_ref(&job))
                .await?
                .remove(&job)
            {
                crate::catalog::OutputFile::project(outputs, &mut result);
            }
            let partial = result["files"]
                .as_array()
                .is_some_and(|files| !files.is_empty());
            let status = if partial { "partial" } else { "error" };
            result["status"] = json!(status);
            result["progress"] = json!(if partial {
                "工作在交付途中中斷，已保留可核對的輸出。"
            } else {
                "公文處理中止，請檢查服務狀態。"
            });
            sqlx::query(&format!("UPDATE {schema}.native_manual_jobs SET status=$3,result=$1,expires=extract(epoch FROM clock_timestamp())+86400 WHERE id=$2")).bind(encrypt(&store,&owner,&result)?).bind(job).bind(status).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok((Self { store, run }, ServiceLease { _connection: lock }))
    }

    pub async fn handles(
        &self,
        owner: &str,
        generation: &str,
        expires: f64,
        kind: &str,
        values: &[Value],
    ) -> Result<Vec<String>> {
        let cap = match kind {
            "doc" => 1000,
            "file" => 500,
            _ => return Err(invalid("Invalid handle kind.")),
        };
        if values.len() > cap || !expires.is_finite() {
            return Err(invalid("Invalid EIP handle batch."));
        }
        let t = format!("{}.native_manual_handles", self.store.schema);
        let mut tx = self.store.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("{}:handles:{owner}", self.store.schema))
            .execute(&mut *tx)
            .await?;
        sqlx::query(&format!("DELETE FROM {t} WHERE expires<=extract(epoch FROM clock_timestamp()) OR (owner=$1 AND generation<>$2)")).bind(owner).bind(generation).execute(&mut *tx).await?;
        let count: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM {t} WHERE owner=$1 AND generation=$2 AND kind=$3"
        ))
        .bind(owner)
        .bind(generation)
        .bind(kind)
        .fetch_one(&mut *tx)
        .await?;
        if count as usize + values.len() > cap {
            sqlx::query(&format!(
                "DELETE FROM {t} WHERE owner=$1 AND generation=$2 AND (kind=$3 OR $3='doc')"
            ))
            .bind(owner)
            .bind(generation)
            .bind(kind)
            .execute(&mut *tx)
            .await?;
        }
        let ids: Vec<_> = values
            .iter()
            .map(|_| format!("native-{}", Uuid::new_v4().simple()))
            .collect();
        let data = values
            .iter()
            .map(|v| encrypt(&self.store, owner, v))
            .collect::<Result<Vec<_>>>()?;
        sqlx::query(&format!("INSERT INTO {t}(id,owner,generation,kind,payload,expires) SELECT id,$1,$2,$3,payload,$4 FROM unnest($5::text[],$6::bytea[]) AS batch(id,payload)")).bind(owner).bind(generation).bind(kind).bind(expires).bind(&ids).bind(data).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(ids)
    }

    pub async fn lookup(
        &self,
        owner: &str,
        generation: &str,
        kind: &str,
        ids: &[String],
    ) -> Result<Vec<Value>> {
        let t = format!("{}.native_manual_handles", self.store.schema);
        let rows=sqlx::query(&format!("SELECT h.payload FROM unnest($4::text[]) WITH ORDINALITY r(id,pos) JOIN {t} h ON h.id=r.id WHERE h.owner=$1 AND h.generation=$2 AND h.kind=$3 AND h.expires>extract(epoch FROM clock_timestamp()) ORDER BY r.pos")).bind(owner).bind(generation).bind(kind).bind(ids).fetch_all(&self.store.pool).await?;
        if rows.len() != ids.len() {
            return Err(invalid("附件已過期，請重新查詢。"));
        }
        rows.iter()
            .map(|r| self.store.decode_owned(owner, r.try_get("payload")?))
            .collect()
    }

    pub async fn admit(
        &self,
        owner: &str,
        generation: &str,
        plan: &Value,
        legacy_count: i64,
    ) -> Result<String> {
        let t = format!("{}.native_manual_jobs", self.store.schema);
        let mut db = self.store.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("{}:manual_admission", self.store.schema))
            .execute(&mut *db)
            .await?;
        let current: String = sqlx::query_scalar(&format!(
            "SELECT run FROM {}.native_manual_worker WHERE singleton FOR SHARE",
            self.store.schema
        ))
        .fetch_one(&mut *db)
        .await?;
        if current != self.run {
            return Err(invalid("Document worker lease expired."));
        }
        sqlx::query(&format!("DELETE FROM {t} WHERE expires<=extract(epoch FROM clock_timestamp()) AND status NOT IN ('queued','running')")).execute(&mut *db).await?;
        let stats:(i64,bool)=sqlx::query_as(&format!("SELECT count(*),coalesce(bool_or(owner=$1 AND status IN ('queued','running')),false) FROM {t}")).bind(owner).fetch_one(&mut *db).await?;
        if stats.0 + legacy_count >= 64 || stats.1 {
            return Err(invalid("已有公文工作執行中，請等待完成。"));
        }
        let id = format!("native-{}", Uuid::new_v4().simple());
        let result = json!({"status":"queued","progress":"等待公文處理資源","result":""});
        sqlx::query(&format!("INSERT INTO {t}(id,owner,generation,run,status,plan,result,created,expires) VALUES($1,$2,$3,$4,'queued',$5,$6,extract(epoch FROM clock_timestamp()),extract(epoch FROM clock_timestamp())+86400)")).bind(&id).bind(owner).bind(generation).bind(&self.run).bind(encrypt(&self.store,owner,plan)?).bind(encrypt(&self.store,owner,&result)?).execute(&mut *db).await?;
        db.commit().await?;
        Ok(id)
    }

    pub async fn update(&self, owner: &str, id: &str, value: &Value) -> Result<()> {
        let status = value["status"]
            .as_str()
            .filter(|s| matches!(*s, "running" | "done" | "partial" | "error" | "attention"))
            .ok_or_else(|| invalid("Invalid document worker status."))?;
        let t = format!("{}.native_manual_jobs", self.store.schema);
        let n=sqlx::query(&format!("UPDATE {t} SET status=$1,result=$2,expires=extract(epoch FROM clock_timestamp())+86400 WHERE id=$3 AND owner=$4 AND run=$5 AND status IN ('queued','running') AND EXISTS(SELECT 1 FROM {}.native_manual_worker WHERE run=$5)",self.store.schema))
            .bind(status).bind(encrypt(&self.store,owner,value)?).bind(id).bind(owner).bind(&self.run).execute(&self.store.pool).await?.rows_affected();
        if n != 1 {
            return Err(invalid("Document job no longer belongs to this worker."));
        }
        Ok(())
    }
    pub async fn job(&self, owner: &str, id: &str) -> Result<Option<Value>> {
        let q = format!(
            "SELECT result FROM {}.native_manual_jobs WHERE id=$1 AND owner=$2 AND expires>extract(epoch FROM clock_timestamp())",
            self.store.schema
        );
        let mut job = sqlx::query_scalar::<_, Vec<u8>>(&q)
            .bind(id)
            .bind(owner)
            .fetch_optional(&self.store.pool)
            .await?
            .map(|v| self.store.decode_owned(owner, &v))
            .transpose()?;
        if let Some(value) = &mut job
            && let Some(files) = self
                .store
                .files_for_jobs(owner, &[id.to_owned()])
                .await?
                .remove(id)
        {
            super::catalog::OutputFile::project(files, value);
        }
        Ok(job)
    }
    pub async fn list(&self, owner: &str) -> Result<Vec<Value>> {
        let q = format!(
            "SELECT id,result FROM {}.native_manual_jobs WHERE owner=$1 AND (expires>extract(epoch FROM clock_timestamp()) OR status IN ('queued','running')) ORDER BY created,id",
            self.store.schema
        );
        let rows = sqlx::query(&q)
            .bind(owner)
            .fetch_all(&self.store.pool)
            .await?;
        rows.iter().map(|row|{
            let item=self.store.decode_owned(owner,row.try_get("result")?)?;
            Ok(json!({"id":row.try_get::<String,_>("id")?,"status":item["status"],"progress":item["progress"]}))
        }).collect()
    }
}
