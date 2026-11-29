//! Run under durable account consent without retaining a browser credential.
use super::*;
use document_workflow::{automatic::AutomaticRecord, scheduler::Claim};

pub(super) async fn approved(db: &sqlx::PgPool, owner: &str) -> Result<(String, Value)> {
    let policy = policy(db, owner).await?;
    let mut model = FUNCTION.to_owned();
    let mut seen = HashSet::new();
    while !model.is_empty() {
        if !seen.insert(model.clone()) || seen.len() > 64 {
            return Err(denied());
        }
        let row: Option<(bool, Option<String>)> = sqlx::query_as(webui_identity::MODEL_READ)
            .bind(owner)
            .bind(&model)
            .bind(true)
            .fetch_optional(db)
            .await
            .map_err(|_| Error::host())?;
        match row {
            Some((true, base)) => model = base.unwrap_or_default(),
            _ => return Err(denied()),
        }
    }
    Ok(policy)
}

struct Outcome {
    phase: &'static str,
    notice: &'static str,
}

pub(super) fn output_progress(current: &Value, complete: bool) -> Value {
    json!({"files":current["files"],"csv_ids":current["csv_ids"],"complete":complete,
        "calendar_pending":current["calendar_pending"],"errors":current["warnings"],
        "date_estimates":current["date_estimates"],"tracking_reminders":current["tracking_reminders"]})
}

pub(crate) async fn run(app: &App, claim: &Claim, pid: i32, task: String) -> Result<()> {
    let _permit = app.slots.acquire().await.map_err(|_| Error::host())?;
    let (mut record, id, mut payload) = AutomaticRecord::load(
        app.catalog.clone(),
        claim.owner.clone(),
        claim.generation.clone(),
        task.clone(),
        "discovered",
    )
    .await
    .map_err(|_| Error::stale())?;
    // A legacy dispatcher may have preserved effects in a discovered record.
    // Keep its receipts and import state for reconciliation.
    if ["source_ids", "source_files", "output", "import"]
        .iter()
        .any(|key| match &payload[key] {
            Value::Null => false,
            Value::Array(items) => !items.is_empty(),
            Value::Object(items) => !items.is_empty(),
            _ => true,
        })
    {
        payload["notice"] = json!("此工作已有先前的處理紀錄，請核對既有檔案與匯入結果。");
        record
            .checkpoint_delivery(pid, "needs_review", &payload)
            .await
            .map_err(|_| Error::stale())?;
        return Ok(());
    }
    record
        .checkpoint_delivery(pid, "processing", &payload)
        .await
        .map_err(|_| Error::stale())?;
    let mut current = json!({"source_ids":[],"files":[],"warnings":[],"calendar_pending":[],"csv_ids":[],"date_estimates":[],"tracking_reminders":[]});
    let result = process(app, claim, pid, &record, &id, &task, &payload, &mut current).await;
    payload["source_ids"] = current["source_ids"].take();
    copy_calendar_results(&current, &mut payload);
    if current["files"]
        .as_array()
        .is_some_and(|files| !files.is_empty())
    {
        payload["output"] = output_progress(
            &current,
            matches!(&result, Ok(Outcome { phase: "done", .. })),
        );
    }
    let (next, notice) = match &result {
        Ok(outcome) => (outcome.phase, outcome.notice),
        Err(err) => ("needs_review", err.1.as_str()),
    };
    let mut message = notice.to_owned();
    if next == "done"
        && let (Some(created), Some(skipped)) = (
            current["import"]["created"].as_u64(),
            current["import"]["skipped"].as_u64(),
        )
    {
        message = format!("已完成文件交付，新增 {created} 筆行程，略過 {skipped} 筆既有行程。");
        if let Some(assigned) = current["calendar_project_assignments"]["assigned_events"]
            .as_u64()
            .filter(|n| *n > 0)
        {
            message.push_str(&format!("已核對 {assigned} 筆行程的專案與成員。"));
        }
        if let Some(attached) = current["calendar_attachments"]["attached_events"]
            .as_u64()
            .filter(|n| *n > 0)
        {
            message.push_str(&format!("已從 {attached} 筆行程讀回附件並核對內容。"));
        }
    }
    if let Some(notes) = current["notices"].as_array() {
        for note in notes.iter().filter_map(Value::as_str) {
            message.push(' ');
            message.push_str(note);
        }
    }
    payload["notice"] = json!(message);
    record
        .checkpoint_delivery(pid, next, &payload)
        .await
        .map_err(|_| Error::stale())?;
    result.map(|_| ())
}

async fn process(
    app: &App,
    claim: &Claim,
    pid: i32,
    record: &AutomaticRecord,
    id: &str,
    job: &str,
    payload: &Value,
    current: &mut Value,
) -> Result<Outcome> {
    let owner = &claim.owner;
    let db = app.webui.as_ref().ok_or_else(Error::host)?;
    let policy = approved(db, owner).await?;
    let session = Arc::new(
        app.accounts
            .session(owner, &claim.generation)
            .await
            .map_err(|_| Error::stale())?,
    );
    let check = || async {
        record
            .delivery_active(pid)
            .await
            .map_err(|_| Error::stale())?;
        if approved(db, owner).await? != policy {
            return Err(denied());
        }
        session.verify().await.map_err(|_| Error::stale())?;
        Ok(session.clone())
    };
    let doc = &payload["document"];
    if doc["id"] != id {
        return Err(Error::stale());
    }
    let folder = doc["folder"].as_str().ok_or_else(Error::stale)?;
    let detail = check()
        .await?
        .document_detail(id, folder)
        .await
        .map_err(|_| Error::host())?;
    let mut selected = detail["attachments"]
        .as_array()
        .ok_or_else(Error::host)?
        .clone();
    if selected.is_empty() {
        return Ok(if payload["no_pdf_recheck_started"] == true {
            Outcome {
                phase: "no_pdf_final",
                notice: "再次確認仍無 PDF 或 Word 附件，已結束自動檢查。",
            }
        } else {
            Outcome {
                phase: "no_pdf",
                notice: "尚無 PDF 或 Word 附件，一小時後再檢查一次。",
            }
        });
    }
    if selected.len() > 10 {
        return Ok(Outcome {
            phase: "needs_review",
            notice: "本件超過十個附件，請至工作台分批處理。",
        });
    }
    for item in &mut selected {
        item["document"] = doc.clone();
    }
    let mut settings = Settings::from_valves(&policy.1).map_err(|_| Error::host())?;
    settings.automatic_calendar(record.tracking_enabled());
    settings.pdf = true;
    settings.word = true;
    let count = selected.len();
    let review = generate(
        app,
        owner,
        job,
        &json!({"selected":selected}),
        current,
        &settings,
        Progress::Automatic {
            record,
            pid,
            payload,
            valves: &policy.1,
            detail: &detail,
        },
        &policy.0,
        check,
    )
    .await?;
    let expected = 2 * count + current["csv_ids"].as_array().map_or(0, Vec::len);
    if review || current["files"].as_array().map(Vec::len) != Some(expected) {
        Ok(Outcome {
            phase: "needs_review",
            notice: "已保留可下載的檔案，行程或文件結果需要人工核對。",
        })
    } else {
        Ok(Outcome {
            phase: "done",
            notice: if current["import"].is_object() {
                "文件已完成，行事曆已同步並讀回核對。"
            } else {
                "PDF 與 Word 已完成，可下載。"
            },
        })
    }
}
