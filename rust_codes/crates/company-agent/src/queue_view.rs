//! Owner-scoped job snapshots used by the browser and MCP consumers.
use serde_json::{Value, json};
use sqlx::{PgPool, Row, postgres::PgRow};

#[derive(Debug)]
pub enum ViewError {
    Missing,
    Unavailable,
}
type Api<T> = Result<T, ViewError>;
const DB: ViewError = ViewError::Unavailable;
const MISSING: ViewError = ViewError::Missing;

pub async fn jobs(db: &PgPool, owner: &str, id: Option<&str>) -> Api<Vec<Value>> {
    let rows = sqlx::query(include_str!("job-snapshot.sql"))
        .bind(owner)
        .bind(id)
        .fetch_all(db)
        .await
        .map_err(|_| DB)?;
    rows.iter().map(view).collect()
}

fn string(row: &PgRow, key: &str) -> Api<String> {
    row.try_get(key).map_err(|_| DB)
}
fn text_json(row: &PgRow, key: &str) -> Api<Value> {
    let raw: Option<String> = row.try_get(key).map_err(|_| DB)?;
    serde_json::from_str(raw.as_deref().unwrap_or("{}")).map_err(|_| DB)
}

fn artifact_links(row: &PgRow, key: &str) -> Api<Value> {
    let mut files: Value = row.try_get(key).map_err(|_| DB)?;
    for file in files.as_array_mut().ok_or(DB)? {
        let id = file["id"].as_str().ok_or(DB)?;
        file["url"] = json!(format!("/agents/artifacts/{id}"));
    }
    Ok(files)
}

fn view(row: &PgRow) -> Api<Value> {
    let mut value = json!({"id":string(row,"id")?,"status":string(row,"status")?,"progress":string(row,"progress")?,
        "kind":string(row,"kind")?,"created":row.try_get::<f64,_>("created").map_err(|_|DB)?,"files":[],"proposals":[],"answer":""});
    if let Some(code) = row
        .try_get::<Option<String>, _>("error_code")
        .map_err(|_| DB)?
    {
        value["error"] = json!({"code":code,"message":value["progress"]});
    }
    if value["status"] == "queued" {
        let running: i64 = row.try_get("running").map_err(|_| DB)?;
        let earlier: i64 = row.try_get("earlier").map_err(|_| DB)?;
        value["progress"] = match (running, earlier) {
            (0, 0) => json!("已排入佇列，等待工作器接手"),
            (r, 0) => json!(format!("已排入佇列，你有 {r} 筆工作執行中")),
            (0, e) => json!(format!("已排入佇列，你有 {e} 筆較早送出的工作也在等待")),
            (r, e) => json!(format!(
                "已排入佇列，你有 {r} 筆工作執行中、{e} 筆較早送出的工作也在等待"
            )),
        };
    }
    if value["kind"] == "document" {
        let result = text_json(row, "document_result")?;
        for (key, default) in [
            ("answer", json!("")),
            ("files", json!([])),
            ("notices", json!([])),
        ] {
            value[key] = result.get(key).cloned().unwrap_or(default);
        }
        // Reconstruct older native receipts from the grouped outputs without rerunning analysis.
        let old_summary = result["groups"].is_array()
            && result["answer"].as_str().is_some_and(|s| {
                s.starts_with("已處理 ")
                    && s.lines().next().is_some_and(|l| l.ends_with(" 組公文。"))
            });
        if result["grouped_report"] == true || old_summary {
            for key in ["groups", "warnings", "calendar_exported"] {
                value[key] = result[key].clone();
            }
            if old_summary {
                value["calendar_exported"] = json!(
                    result["files"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|f| f["kind"] == "calendar_csv")
                );
            }
            render_document(&mut value)?;
        }
        value["resumable"] = json!(false);
        return Ok(value);
    }
    let result = text_json(row, "result")?;
    if value["kind"] != "company" {
        for (to, from, default) in [
            ("answer", "notice", json!("")),
            ("notices", "notices", json!([])),
            ("warnings", "warnings", json!([])),
            ("analysis_errors", "errors", json!([])),
        ] {
            value[to] = result.get(from).cloned().unwrap_or(default);
        }
        value["resumable"] = json!(false);
        value["files"] = artifact_links(row, "files")?;
        return Ok(value);
    }
    if row
        .try_get::<Option<String>, _>("engine_job")
        .map_err(|_| DB)?
        .is_none()
    {
        return Ok(value);
    }
    if row
        .try_get::<Option<String>, _>("result")
        .map_err(|_| DB)?
        .is_none()
    {
        return Err(MISSING);
    }
    for field in [
        "proposals",
        "answer",
        "tool_feedback",
        "delegations",
        "usage",
        "notices",
        "web_sources",
        "budget",
        "resumable",
    ] {
        value[field] = result.get(field).cloned().unwrap_or_else(|| {
            if field == "answer" {
                json!("")
            } else {
                json!([])
            }
        });
    }
    value["requires_restart"] = json!(result.get("graph_version").is_some_and(|v| v != 31));
    if value["requires_restart"] == true {
        value["resumable"] = json!(false);
        value["notices"].as_array_mut().ok_or(DB)?.push(json!(
            "此工作建立於更新前，請另開新工作繼續；原有成果仍可下載。"
        ));
    }
    if let Some(limit) = row
        .try_get::<Option<i32>, _>("step_limit")
        .map_err(|_| DB)?
    {
        let mut budget = result.get("budget").cloned().unwrap_or_else(|| json!({}));
        if !budget.is_object() {
            return Err(DB);
        }
        budget["used"] = json!(row.try_get::<i32, _>("attempts").map_err(|_| DB)?);
        budget["limit"] = json!(limit);
        budget["maximum"] = json!(80);
        value["budget"] = budget;
    }
    value["files"] = artifact_links(row, "files")?;
    value["artifact_history"] = artifact_links(row, "artifact_history")?;
    for (field, default) in [
        ("delivery_validation", json!([])),
        ("orchestration_mode", json!("delegated")),
        ("office_execution_mode", json!("flexible")),
    ] {
        value[field] = result.get(field).cloned().unwrap_or(default);
    }
    Ok(value)
}

pub fn render_document(job: &mut Value) -> Result<(), ViewError> {
    if let Some(groups) = job.get("groups").and_then(Value::as_array) {
        let mut groups = groups.clone();
        let files = job["files"].as_array().ok_or(DB)?;
        for group in &mut groups {
            if let Some(items) = group["files"].as_array_mut() {
                items.retain(|item| files.iter().any(|f| f["id"] == item["id"]));
            }
        }
        job["groups"] = json!(groups);
    }
    if job["groups"].is_array() {
        job["answer"] = json!(
            crate::document_answer::render(job, job["files"].as_array().ok_or(DB)?).ok_or(DB)?
        );
    }
    Ok(())
}
use document_workflow::catalog::OutputFile;
pub fn merge_document_files(job: &mut Value, receipts: &[OutputFile]) -> Result<(), ViewError> {
    let mut files = vec![];
    let hidden = |id: &str| {
        receipts.iter().any(|f| {
            f.id == id && matches!(f.state.as_str(), "deleting" | "delete_unknown" | "deleted")
        })
    };
    for f in receipts.iter().filter(|f| !hidden(&f.id)) {
        files.push(json!({"id":f.id,"name":f.name,"kind":f.kind,"url":f.url}));
    }
    for item in job["files"].as_array().ok_or(ViewError::Unavailable)? {
        let id = item["id"].as_str().ok_or(ViewError::Unavailable)?;
        if !hidden(id) {
            if let Some(prior) = files.iter_mut().find(|f| f["id"] == id) {
                *prior = item.clone();
            } else {
                files.push(item.clone());
            }
        }
    }
    job["files"] = json!(files);
    render_document(job)?;
    if receipts
        .iter()
        .any(|f| matches!(f.state.as_str(), "deleting" | "delete_unknown"))
    {
        job["notices"]
            .as_array_mut()
            .ok_or(ViewError::Unavailable)?
            .push(json!("部分輸出的刪除結果待核對，未重送刪除。"));
    }
    Ok(())
}
