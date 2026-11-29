//! Paginated, owner-scoped EIP workbench status.
use super::{Result, catalog::OutputCatalog, invalid};
use chrono::{DateTime, NaiveDateTime, SecondsFormat, TimeZone};
use chrono_tz::Asia::Taipei;
use serde_json::{Value, json};
use sqlx::Row;

fn recorded(value: &Value) -> Result<Value> {
    let Some(s) = value.as_str() else {
        return Ok(Value::Null);
    };
    if s.len() < 19 || !matches!(s.as_bytes().get(10), Some(b'T' | b' ')) {
        return Ok(Value::Null);
    }
    let text = s.replacen(' ', "T", 1);
    let date = if let Ok(zoned) = DateTime::parse_from_rfc3339(&text) {
        zoned.with_timezone(&Taipei)
    } else {
        let local = NaiveDateTime::parse_from_str(&text, "%Y-%m-%dT%H:%M:%S%.f")?;
        Taipei
            .from_local_datetime(&local)
            .earliest()
            .ok_or_else(|| invalid("Invalid EIP folder time."))?
    };
    Ok(json!(date.to_rfc3339_opts(SecondsFormat::Secs, false)))
}
fn list(data: &Value, key: &str) -> Value {
    data.get(key).cloned().unwrap_or_else(|| json!([]))
}
impl OutputCatalog {
    pub async fn workbench_status(
        &self,
        owner: &str,
        page: i64,
        size: i64,
        tracking_pairs: &str,
    ) -> Result<Value> {
        if !(1..=1_000_000).contains(&page) || !(1..=20).contains(&size) {
            return Err(invalid("Invalid history pagination."));
        }
        let s = &self.schema;
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
        let account=sqlx::query(&format!("SELECT enabled,identity,next_run,last_run,message,scan_start FROM {s}.accounts WHERE owner=$1"))
            .bind(owner).fetch_optional(&mut *tx).await?;
        let automatic = if let Some(row) = account {
            let identity: &str = row.try_get("identity")?;
            json!({"enabled":row.try_get::<bool,_>("enabled")?,"identity":identity,"next_run":row.try_get::<f64,_>("next_run")?,
                   "last_run":row.try_get::<Option<f64>,_>("last_run")?,"message":row.try_get::<&str,_>("message")?,
                   "scan_start":row.try_get::<f64,_>("scan_start")?,
                   "tracking_reminders_enabled":crate::tracking_enabled(owner, identity, tracking_pairs)})
        } else {
            Value::Null
        };
        let total: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM {s}.tasks WHERE owner=$1"))
                .bind(owner)
                .fetch_one(&mut *tx)
                .await?;
        let pages = ((total + size - 1) / size).max(1);
        let page = page.min(pages);
        let rows=sqlx::query(&format!("SELECT t.id,t.phase,t.payload,l.first_detected_at::text::float8 AS first_detected_at,l.last_processed_at::text::float8 AS last_processed_at
            FROM {s}.tasks t LEFT JOIN {s}.task_timeline l ON l.task_id=t.id WHERE t.owner=$1 ORDER BY t.updated DESC,t.id DESC LIMIT $2 OFFSET $3"))
            .bind(owner).bind(size).bind((page-1)*size).fetch_all(&mut *tx).await?;
        let mut tasks = Vec::with_capacity(rows.len());
        for row in rows {
            let payload = self.decode_owned(owner, row.try_get("payload")?)?;
            let output = &payload["output"];
            let phase: &str = row.try_get("phase")?;
            let mut issues = Vec::new();
            if payload["input_issue"]["reason"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            {
                issues.push(payload["input_issue"].clone());
            }
            if let Some(extra) = output["validation_issues"].as_array() {
                issues.extend(extra.iter().cloned());
            }
            tasks.push(json!({"id":row.try_get::<&str,_>("id")?,"phase":phase,
                "subject":payload["document"].get("subject").cloned().unwrap_or_else(||json!("")),
                "eip_recorded_at":recorded(&payload["document"]["date"])?,
                "first_detected_at":row.try_get::<Option<f64>,_>("first_detected_at")?,
                "last_processed_at":row.try_get::<Option<f64>,_>("last_processed_at")?,
                "notice":payload.get("notice").cloned().unwrap_or_else(||json!("執行中／等待下一輪")),
                "errors":if matches!(phase,"done"|"needs_review"){list(output,"errors")}else{json!([])},
                "calendar_pending":list(output,"calendar_pending"),"validation_issues":issues,
                "date_estimates":list(output,"date_estimates"),"tracking_reminders":list(output,"tracking_reminders"),
                "files":list(output,"files"),"calendar_sync":payload["import"],"calendar_reconciliation":list(&payload,"calendar_reconciliation")}));
        }
        tx.commit().await?;
        let ids: Vec<_> = tasks
            .iter()
            .filter_map(|t| t["id"].as_str().map(str::to_owned))
            .collect();
        let mut receipts = self.files_for_jobs(owner, &ids).await?;
        for task in &mut tasks {
            if let Some(files) = task["id"].as_str().and_then(|id| receipts.remove(id)) {
                super::catalog::OutputFile::project(files, task);
            }
        }
        Ok(
            json!({"session":{"saved_credentials":!automatic.is_null()},"automatic":automatic,"automatic_results":tasks,
            "automatic_pagination":{"page":page,"page_size":size,"total":total,"pages":pages}}),
        )
    }
}
