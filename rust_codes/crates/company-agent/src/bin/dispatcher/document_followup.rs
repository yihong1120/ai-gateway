//! Resolve one expiring, source-bound reminder selection from a saved WebUI turn.
use super::{document_worker, Engine};
use anyhow::{ensure, Context, Result};
use document_workflow::{
    analysis_registry::{cache_key, Reservation},
    catalog::OutputCatalog,
    continuations::{Record, Reminder},
    document_policy::UploadPolicy,
    instruction_plan, webui_outputs, HEADERS,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::Path};
use uuid::Uuid;

fn err(e: Box<dyn std::error::Error + Send + Sync>) -> anyhow::Error {
    anyhow::Error::from_boxed(e)
}
async fn allowed(engine: &Engine, owner: &str, id: &str, revision: &str) -> Result<UploadPolicy> {
    document_worker::active(engine, owner, id)
        .await
        .map_err(err)?;
    let (chat,requests,instruction):(String,Vec<String>,String)=sqlx::query_as("SELECT chat,array_prepend(request_id,request_aliases),payload::jsonb->>'instruction' FROM web_jobs WHERE owner=$1 AND id=$2 AND kind='document'").bind(owner).bind(id).fetch_one(&engine.db).await?;
    let turns:Vec<Value>=sqlx::query_scalar("SELECT u.content::jsonb FROM chat_message a JOIN chat c ON c.id=a.chat_id JOIN chat_message u ON u.chat_id=a.chat_id AND u.id=a.chat_id||'-'||a.parent_id WHERE c.user_id=$1 AND c.id=$2 AND a.role='assistant' AND substr(a.id,length(c.id)+2)=ANY($3) AND u.role='user' AND coalesce(u.files::jsonb,'[]'::jsonb) IN ('[]'::jsonb,'null'::jsonb)")
        .bind(owner).bind(chat).bind(requests).fetch_all(&engine.users).await?;
    ensure!(
        turns
            .iter()
            .any(|m| m.as_str() == Some(instruction.as_str())
                || m.as_array()
                    .is_some_and(|parts| parts.iter().all(|p| p["type"] == "text")
                        && parts
                            .iter()
                            .filter_map(|p| p["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                            == instruction)),
        "期限選擇訊息已變更。"
    );
    let p = UploadPolicy::load(&engine.users, owner)
        .await
        .map_err(err)?;
    ensure!(p.accepts_revision(revision), "公文處理設定已更新。");
    Ok(p)
}
async fn verify_sources(engine: &Engine, root: &Path, record: &Record) -> Result<()> {
    let ids = &record.payload.source_file_ids;
    ensure!(!ids.is_empty() && ids.len() <= 50, "附件識別不完整。");
    let mut pins = Vec::new();
    for id in ids {
        let _: (String, String, Vec<u8>) =
            webui_outputs::read_owned(&engine.users, root, &record.owner, id, 100 * 1024 * 1024)
                .await
                .map_err(err)?;
        let hash: String = sqlx::query_scalar(
            "SELECT coalesce(to_jsonb(f)->>'hash','') FROM file f WHERE id=$1 AND user_id=$2",
        )
        .bind(id)
        .bind(&record.owner)
        .fetch_one(&engine.users)
        .await?;
        pins.push(format!("{id}\u{1f}{hash}"));
    }
    pins.sort();
    ensure!(
        format!(
            "sha256:{:x}",
            Sha256::digest(pins.join("\u{1e}").as_bytes())
        ) == record.fingerprint,
        "附件版本已變更。"
    );
    Ok(())
}
fn output_id(record: &Record) -> Result<String> {
    let compact = serde_json::to_string(&json!([
        record.owner,
        record.chat,
        record.created_at,
        record.fingerprint
    ]))?;
    let mut ascii = String::new();
    for c in compact.chars() {
        if c.is_ascii() {
            ascii.push(c)
        } else {
            for u in c.encode_utf16(&mut [0; 2]) {
                use std::fmt::Write;
                write!(ascii, "\\u{u:04x}")?;
            }
        }
    }
    Ok(Uuid::new_v5(&Uuid::NAMESPACE_URL, ascii.as_bytes()).to_string())
}
fn question(p: &Reminder, reason: &str) -> String {
    let mut text = format!("{reason}\n請回覆「全部」或其中一個期限的日期或編號。");
    for (index, row) in p.calendar_rows.iter().enumerate() {
        if let Some(date) = row.get("Start Date") {
            text.push_str(&format!("\n- {index}：{date}"));
        }
    }
    text
}
async fn finish(
    engine: &Engine,
    owner: &str,
    id: &str,
    text: &str,
    files: Vec<Value>,
) -> Result<()> {
    document_worker::finish(
        engine,
        owner,
        id,
        "done",
        &json!({"answer":text,"files":files}),
    )
    .await
}
fn choice(value: &Value, n: usize) -> Result<Option<Option<usize>>> {
    let fields = value.as_object().context("無效的期限選擇。")?;
    ensure!(
        fields.keys().all(|s| matches!(
            s.as_str(),
            "version" | "decision" | "selected_deadline_index" | "clarification"
        )) && value.get("version").is_none_or(|v| v.as_u64() == Some(1)),
        "無效的期限選擇。"
    );
    match value["decision"].as_str() {
        Some("all_verified_deadlines")
            if value["selected_deadline_index"].is_null() && value["clarification"].is_null() =>
        {
            Ok(Some(None))
        }
        Some("selected_verified_deadline") if value["clarification"].is_null() => Ok(Some(Some(
            value["selected_deadline_index"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|i| *i < n)
                .context("無效的期限編號。")?,
        ))),
        Some("needs_clarification")
            if value["selected_deadline_index"].is_null()
                && value["clarification"].as_str().is_some_and(|s| {
                    !s.trim().is_empty()
                        && s.chars().count() <= 300
                        && !s.contains(['\n', '\r', '\0'])
                }) =>
        {
            Ok(None)
        }
        _ => anyhow::bail!("無效的期限選擇。"),
    }
}
pub(super) async fn execute(
    engine: &Engine,
    catalog: &OutputCatalog,
    root: &Path,
    owner: &str,
    id: &str,
    payload: &Value,
) -> Result<()> {
    let revision = payload["content_hash"]
        .as_str()
        .context("缺少公文設定版本。")?;
    let p = allowed(engine, owner, id, revision).await?;
    let chat: String = sqlx::query_scalar(
        "SELECT chat FROM web_jobs WHERE id=$1 AND owner=$2 AND kind='document'",
    )
    .bind(id)
    .bind(owner)
    .fetch_one(&engine.db)
    .await?;
    let generation = payload["generation"]
        .as_i64()
        .context("缺少期限選擇版本。")?;
    let fingerprint = payload["fingerprint"].as_str().context("缺少附件識別。")?;
    let existing = catalog
        .get_continuation(owner, &chat, false)
        .await
        .map_err(err)?;
    let reviewing = existing.is_none();
    let record = match existing {
        Some(r) => Some(r),
        None => catalog
            .get_continuation(owner, &chat, true)
            .await
            .map_err(err)?,
    };
    let Some(mut record) =
        record.filter(|r| r.generation == generation && r.fingerprint == fingerprint)
    else {
        return finish(
            engine,
            owner,
            id,
            "期限選擇已被取代或逾時，請重新附加公文。",
            vec![],
        )
        .await;
    };
    verify_sources(engine, root, &record).await?;
    let key = output_id(&record)?;
    let source = record
        .payload
        .source_file_ids
        .first()
        .context("缺少附件。")?
        .clone();
    let stem = Path::new(&record.payload.csv_base_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("行事曆");
    let name = format!("{stem}_補充提醒.csv");
    if reviewing {
        let receipt = catalog.receipt(owner, &key).await.map_err(err)?;
        ensure!(
            receipt.name == name
                && receipt.source == source
                && receipt.kind == "calendar_csv_pending_reminder",
            "先前下載檔需要核對。"
        );
        if receipt.state == "not_written" {
            catalog
                .advance_continuation(owner, &chat, generation, &record.payload)
                .await
                .map_err(err)?;
            return finish(
                engine,
                owner,
                id,
                "先前下載檔確認未建立，請再次回覆期限選項。",
                vec![],
            )
            .await;
        }
        ensure!(receipt.state == "stored", "先前輸出結果待核對。");
        let (saved, hash, data) =
            webui_outputs::read_owned(&engine.users, root, owner, &key, 10 * 1024 * 1024)
                .await
                .map_err(err)?;
        ensure!(
            hash == receipt.sha256
                && saved == name
                && (receipt.size == 0 || data.len() as u64 == receipt.size),
            "先前下載檔需要核對。"
        );
        allowed(engine, owner, id, revision).await?;
        catalog
            .finalize_continuation(owner, &chat, generation)
            .await
            .map_err(err)?;
        return finish(engine,owner,id,"已找回先前建立的行事曆 CSV。",vec![json!({"id":key,"name":name,"url":format!("/api/v1/files/{key}/content?attachment=true"),"kind":receipt.kind})]).await;
    }
    let message = payload["instruction"]
        .as_str()
        .context("缺少期限選擇。")?
        .trim();
    let options = record
        .payload
        .calendar_rows
        .iter()
        .map(|row| row.get("Start Date").cloned().unwrap_or_default())
        .collect::<Vec<_>>();
    if message.is_empty() {
        return finish(
            engine,
            owner,
            id,
            &question(&record.payload, "請選擇提醒期限。"),
            vec![],
        )
        .await;
    }
    let prepared = instruction_plan::Settings::from_valves(&p.valves)
        .and_then(|s| s.prepare_choice(message, &options, &p.subject))
        .map_err(err)?;
    let scope = format!("document-reminder:{owner}");
    let cache = cache_key(
        &scope,
        "choice",
        vec![
            json!([chat, generation, fingerprint]),
            prepared.fingerprint(),
        ],
    );
    let reservation = catalog
        .reserve_analysis(&scope, &cache)
        .await
        .map_err(err)?;
    catalog
        .analysis_use(&scope, &cache, owner, id)
        .await
        .map_err(err)?;
    let value = match reservation {
        Reservation::Ready(v) => v,
        Reservation::Producer(lease) => {
            if allowed(engine, owner, id, revision).await.is_err() {
                lease.not_started().await.map_err(err)?;
                anyhow::bail!("公文授權已變更。");
            }
            let reply = prepared.execute().await;
            if reply["error"] == "http" && reply["status"] == 429 {
                lease.not_started().await.map_err(err)?;
                anyhow::bail!("期限模型暫時達流量限制。");
            }
            let v = reply.get("value").context("期限模型未傳回結果。")?.clone();
            choice(&v, options.len())?;
            lease.publish(v.clone()).await.map_err(err)?;
            v
        }
    };
    allowed(engine, owner, id, revision).await?;
    let Some(selected) = choice(&value, options.len())? else {
        return finish(
            engine,
            owner,
            id,
            &question(&record.payload, "仍需確認要套用的期限。"),
            vec![],
        )
        .await;
    };
    let pending = &mut record.payload;
    let operation = usize::try_from(pending.unresolved_operation_index)?;
    let target = pending
        .job_plan
        .calendar_operations
        .get_mut(operation)
        .context("無效的提醒操作。")?;
    ensure!(
        target.target == "single_verified_deadline",
        "提醒操作無效。"
    );
    let mut selected_indices = pending
        .selected_deadline_indices
        .iter()
        .map(|(i, n)| Ok((usize::try_from(*i)?, *n)))
        .collect::<Result<HashMap<_, _>>>()?;
    if let Some(index) = selected {
        selected_indices.insert(operation, index as i64);
    } else {
        target.target = "all_verified_deadlines".into();
        selected_indices.remove(&operation);
    }
    pending.selected_deadline_indices = selected_indices
        .iter()
        .map(|(i, n)| (*i as i64, *n))
        .collect();
    pending.selected_deadline_indices.sort_unstable();
    let mut rows = pending
        .calendar_rows
        .iter()
        .map(serde_json::to_value)
        .collect::<serde_json::Result<Vec<_>>>()?;
    let ops = &pending.job_plan.calendar_operations;
    let transformed = document_workflow::reminder_rows::transform(
        &rows,
        ops.iter()
            .map(|o| (o.title.clone(), o.target.clone(), o.offset_days, o.all_day))
            .collect(),
        selected_indices.clone(),
        false,
    )
    .map_err(err)?;
    let next = (0..ops.len()).find(|i| {
        ops[*i].target == "single_verified_deadline"
            && !selected_indices.contains_key(i)
            && transformed["reports"][i]["clarification"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
    });
    for pair in transformed["additions"]
        .as_array()
        .context("無效的期限處理結果。")?
    {
        rows.push(pair[1].clone());
    }
    let csv = if next.is_none() && pending.job_plan.outputs.calendar_csv {
        let csvrows = rows
            .iter()
            .map(|v| HEADERS.map(|h| v[h].as_str().unwrap_or_default().to_owned()))
            .collect::<Vec<_>>();
        Some(document_workflow::export_reviewed_calendar(&csvrows).map_err(err)?)
    } else {
        None
    };
    verify_sources(engine, root, &record).await?;
    allowed(engine, owner, id, revision).await?;
    let claimed = catalog
        .claim_continuation(owner, &chat, fingerprint, Some(generation))
        .await
        .map_err(err)?
        .context("期限選擇已被取代或逾時。")?;
    if let Some(index) = next {
        record.payload.unresolved_operation_index = index as i64;
        ensure!(
            catalog
                .advance_continuation(owner, &chat, claimed.generation, &record.payload)
                .await
                .map_err(err)?,
            "期限選擇已失效。"
        );
        return finish(
            engine,
            owner,
            id,
            &question(&record.payload, "還有另一個提醒需要選擇期限。"),
            vec![],
        )
        .await;
    }
    let mut files = Vec::new();
    if let Some(bytes) = csv {
        let mut receipt = webui_outputs::receipt(
            owner,
            id,
            &source,
            "calendar_csv_pending_reminder",
            &name,
            "reminder",
            &bytes,
        );
        receipt.id = key;
        let v = webui_outputs::publish(
            &engine.users,
            catalog,
            root,
            &receipt,
            "text/csv; charset=utf-8",
            &record.payload.source_file_ids,
            bytes,
        )
        .await
        .map_err(err)?;
        files.push(v);
    }
    let mut text = format!("已完成期限選擇，共 {} 筆行事曆項目。", rows.len());
    if record.payload.job_plan.eip_calendar.request != "none" {
        text.push_str(" 請至 EIP 工作台預覽並確認寫入。");
    }
    finish(engine, owner, id, &text, files).await?;
    catalog
        .finalize_continuation(owner, &chat, claimed.generation)
        .await
        .map_err(err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolution_can_only_select_an_existing_verified_index() {
        assert_eq!(
            choice(
                &json!({"decision":"selected_verified_deadline","selected_deadline_index":0}),
                2
            )
            .unwrap(),
            Some(Some(0))
        );
        assert_eq!(
            choice(&json!({"decision":"all_verified_deadlines"}), 2).unwrap(),
            Some(None)
        );
        for bad in [
            json!({"decision":"selected_verified_deadline","selected_deadline_index":2}),
            json!({"decision":"selected_verified_deadline","selected_deadline_index":true}),
            json!({"decision":"all_verified_deadlines","operation":"write"}),
            json!({"decision":"needs_clarification","clarification":"a\n additional action"}),
        ] {
            assert!(choice(&bad, 2).is_err());
        }
    }
}
