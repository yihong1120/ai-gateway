//! Private draft versions are immutable. Only the latest approved version can be delivered.
use super::{office_delivery::write_native_draft, office_edits::format, Engine, Input};
use anyhow::{ensure, Context, Result};
use company_agent::{bound_reads::pdf, Role};
use serde_json::{json, Value};
use sqlx::PgConnection;
use std::collections::HashSet;

pub(super) fn inspected(messages: &[Value], args: &Value) -> bool {
    let mut calls = HashSet::new();
    for message in messages {
        if message["role"] == "assistant" {
            for call in message["tool_calls"].as_array().into_iter().flatten() {
                if call["function"]["name"] == "inspect_artifact" {
                    if let Some(id) = call["id"].as_str() {
                        calls.insert(id);
                    }
                }
            }
            continue;
        }
        if message["role"] != "tool"
            || !message["tool_call_id"]
                .as_str()
                .is_some_and(|id| calls.remove(id))
        {
            continue;
        }
        let Some(result) = message["content"]
            .as_str()
            .and_then(|v| serde_json::from_str::<Value>(v).ok())
        else {
            continue;
        };
        if result["artifact_id"] == args["artifact_id"]
            && result["sha256"] == args["sha256"]
            && result["blocks"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|b| b["runs"].as_array().into_iter().flatten())
                .any(|r| r["location"] == args["location"] && r["text"] == args["expected"])
        {
            return true;
        }
    }
    false
}
impl Engine {
    pub(super) async fn revise_office_draft(
        &self,
        db: &mut PgConnection,
        row: &Input,
        role: Role,
        args: &Value,
    ) -> Result<Value> {
        let journal = row.state.roles.as_ref().context("missing office role")?;
        ensure!(
            journal.inspected_draft(role, args),
            "請先讀取這份草稿的指定文字。"
        );
        let id = args["artifact_id"].as_str().context("missing source")?;
        let sha = args["sha256"].as_str().context("missing sha")?;
        let name = args["name"].as_str().context("missing output name")?;
        let files = self.calendar_outputs(db, row).await?;
        ensure!(
            files
                .iter()
                .any(|f| f["office"] == true && f["id"] == id && f["sha256"] == sha),
            "草稿版本已更新。"
        );
        let (original, data):(String,Vec<u8>)=sqlx::query_as("SELECT name,data FROM artifacts WHERE owner=$1 AND job=$2 AND id=$3 AND sha=$4 AND sha=encode(sha256(data),'hex') AND lifecycle='draft' FOR UPDATE").bind(&row.owner).bind(&row.job).bind(id).bind(sha).fetch_one(&mut *db).await?;
        let ext = format(&original)?;
        ensure!(ext == format(name)?, "草稿修訂須保留檔案類型。");
        let bytes = pdf::edit_office_run(&data, &ext, args).await?;
        if original == name {
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM artifacts WHERE owner=$1 AND job=$2 AND lower(name)=lower($3) AND lifecycle<>'superseded'").bind(&row.owner).bind(&row.job).bind(name).fetch_one(&mut *db).await?;
            ensure!(count == 1, "同名草稿版本不明確。");
            sqlx::query("UPDATE artifacts SET lifecycle='superseded' WHERE owner=$1 AND job=$2 AND id=$3 AND lifecycle='draft'").bind(&row.owner).bind(&row.job).bind(id).execute(&mut *db).await?;
        }
        let mut result = write_native_draft(db, row, name, bytes).await?;
        result["revises"] = json!({"artifact_id":id,"sha256":sha});
        if original == name {
            let new_id = result["id"].as_str().context("missing new version")?;
            sqlx::query("UPDATE artifacts SET superseded_by=$4 WHERE owner=$1 AND job=$2 AND id=$3 AND lifecycle='superseded'").bind(&row.owner).bind(&row.job).bind(id).bind(new_id).execute(&mut *db).await?;
            result["supersedes"] = json!(id);
        }
        Ok(result)
    }
    pub(super) async fn supersede_office_draft(
        &self,
        db: &mut PgConnection,
        row: &Input,
        plan: &Value,
        args: &Value,
    ) -> Result<Value> {
        let old = args["old_id"].as_str().context("missing old id")?;
        let new = args["new_id"].as_str().context("missing replacement")?;
        ensure!(old != new, "兩版本相同。");
        let files = self.calendar_outputs(db, row).await?;
        let find = |id: &str, sha: &Value| -> Result<&str> {
            files
                .iter()
                .find(|f| f["office"] == true && f["id"] == id && &f["sha256"] == sha)
                .and_then(|f| f["name"].as_str())
                .context("草稿版本無效。")
        };
        let old_name = find(old, &args["old_sha256"])?;
        let new_name = find(new, &args["new_sha256"])?;
        let suffix = |name: &str| {
            std::path::Path::new(name)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        ensure!(suffix(old_name) == suffix(new_name), "成果格式不符。");
        ensure!(
            old_name == new_name
                || !plan["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|f| f["name"] == old_name),
            "交付計畫要求保留舊檔名。"
        );
        let update=sqlx::query("UPDATE artifacts SET lifecycle='superseded',superseded_by=$4 WHERE owner=$1 AND job=$2 AND id=$3 AND lifecycle='draft'").bind(&row.owner).bind(&row.job).bind(old).bind(new).execute(db).await?;
        ensure!(update.rows_affected() == 1, "舊版本不可取代。");
        Ok(json!({"superseded":old,"replacement":new}))
    }
}
