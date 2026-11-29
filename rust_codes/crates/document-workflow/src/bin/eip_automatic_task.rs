//! Drive a single verified EIP attachment or analysis phase over a private stdio
//! channel. Each durable checkpoint is acknowledged before an external operation.
use document_workflow::{Result, automatic::AutomaticRecord, catalog::OutputCatalog, office};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{self, BufRead, Write},
    path::Path,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    owner: String,
    generation: String,
    task_id: String,
    phase: String,
    tracking: bool,
}
struct Input {
    document_id: String,
    payload: Value,
    tracking: bool,
}

struct Host {
    input: io::Lines<io::BufReader<io::Stdin>>,
    record: AutomaticRecord,
}
fn invalid() -> io::Error {
    io::Error::other("Invalid automatic EIP operation.")
}
impl Host {
    fn read(&mut self) -> Result<Value> {
        let line = self.input.next().ok_or_else(invalid)??;
        Ok(serde_json::from_str(&line)?)
    }
    fn send(&mut self, msg: &Value) -> Result<()> {
        let mut out = io::stdout().lock();
        serde_json::to_writer(&mut out, msg)?;
        out.write_all(b"\n")?;
        out.flush()?;
        Ok(())
    }
    fn op(&mut self, op: &str, request: Value) -> Result<Value> {
        self.send(&json!({"op":op,"request":request}))?;
        self.read()?
            .get("value")
            .cloned()
            .ok_or_else(|| invalid().into())
    }
    async fn save(&mut self, phase: &str, payload: &Value) -> Result<()> {
        self.record.checkpoint(phase, payload).await?;
        self.op("checkpoint", json!({"phase":phase,"payload":payload}))?;
        Ok(())
    }
}

fn populated(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

async fn download(host: &mut Host, input: &mut Input) -> Result<bool> {
    let p = &mut input.payload;
    host.save("downloading", p).await?;
    let detail = host.op("detail", p["document"].clone())?;
    p["date_context"] = detail["context"].clone();
    let attachments = detail["attachments"].as_array().ok_or_else(invalid)?;
    if attachments.is_empty() {
        let repeat = populated(&p["no_pdf_recheck_started"]);
        p["notice"] = json!(if repeat {
            "已於一小時後再次確認，仍沒有 PDF／DOCX／DOC 附件；未將 EIP 表單網頁當成公文處理，已結束自動補件檢查。後續若補上附件，請由 EIP 手動處理重新啟動。"
        } else {
            "沒有 PDF／DOCX／DOC 附件；未將 EIP 表單網頁當成公文處理。一小時後將再確認一次是否補件；仍無附件即不再自動掃描。"
        });
        host.save(if repeat { "no_pdf_final" } else { "no_pdf" }, p)
            .await?;
        return Ok(false);
    }
    if attachments.len() > 10 {
        p["input_issue"] = json!({"code":"too_many_attachments","attachment_count":attachments.len(),"max_attachments":10});
        p["notice"] = json!(format!(
            "本件有 {} 個 PDF／Word 附件，超過每件最多 10 個附件的限制；請至工作台分批選取處理。其他文件繼續自動處理。",
            attachments.len()
        ));
        host.save("needs_review", p).await?;
        return Ok(false);
    }
    p["source_ids"] = json!([]);
    if p.get("source_files").is_none() {
        p["source_files"] = json!({});
    }
    for a in attachments {
        host.op("active", Value::Null)?;
        let name = a["name"].as_str().ok_or_else(invalid)?;
        let url = a["url"].as_str().ok_or_else(invalid)?;
        let key = format!("{:x}", Sha256::digest(format!("{url}\0{name}").as_bytes()));
        let id = if let Some(id) = p["source_files"].get(&key) {
            id.clone()
        } else {
            let temp = tempfile::tempdir()?;
            let suffix = Path::new(name)
                .extension()
                .and_then(|s| s.to_str())
                .ok_or_else(invalid)?;
            if !["pdf", "doc", "docx", "odt"].contains(&suffix.to_ascii_lowercase().as_str()) {
                return Err(invalid().into());
            }
            let path = temp.path().join(format!("source.{suffix}"));
            host.op("download", json!({"attachment":a,"path":path}))?;
            let pdf = office::normalize(&path, None).await?;
            let display = Path::new(name)
                .with_extension("pdf")
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(invalid)?
                .to_owned();
            let id = host.op("source", json!({"part":key,"name":display,"path":pdf.path}))?;
            if id.as_str().is_none_or(str::is_empty) {
                return Err(invalid().into());
            }
            p["source_files"][&key] = id.clone();
            id
        };
        p["source_ids"].as_array_mut().ok_or_else(invalid)?.push(id);
        host.save("downloading", p).await?;
    }
    host.save("downloaded", p).await?;
    Ok(true)
}

fn partial_calendar(result: &Value) -> bool {
    let Some(errors) = result["errors"].as_array() else {
        return false;
    };
    let Some(pending) = result["calendar_pending"].as_array() else {
        return false;
    };
    !populated(&result["complete"])
        && populated(&result["calendar_ready"])
        && populated(&result["csv_ids"])
        && !errors.is_empty()
        && !pending.is_empty()
        && !populated(&result["calendar_errors"])
        && !populated(&result["warnings"])
        && errors.iter().all(|error| {
            error.as_str().is_some_and(|s| {
                let reason = s
                    .strip_prefix("第 ")
                    .and_then(|v| v.split_once(" 組："))
                    .filter(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
                    .map(|(_, v)| v)
                    .unwrap_or(s);
                pending.contains(&json!(reason))
            })
        })
}

async fn analyze(host: &mut Host, input: &mut Input) -> Result<bool> {
    let p = &mut input.payload;
    host.save("processing", p).await?;
    if !populated(&p["date_context"]) {
        let detail = host.op("detail", p["document"].clone())?;
        p["date_context"] = detail["context"].clone();
    }
    if p["date_context"]["flow_id"] != input.document_id {
        return Err(invalid().into());
    }
    let recheck = &p["relative_date_recheck"];
    let validate = json!({"exports":recheck["retained_exports"],"hashes":recheck["retained_sha256"],"ids":p["source_ids"]});
    let retained = if recheck["revision"] == "eip-relative-date-estimate-v1" {
        Some(host.op("retained", validate.clone())?)
    } else {
        None
    };
    let reply=host.op("analyze",json!({"ids":p["source_ids"],"context":p["date_context"],"tracking":input.tracking,"calendar_only":retained.is_some()}))?;
    if let Some(issue) = reply.get("validation_issue") {
        p["input_issue"] = if populated(issue) {
            issue.clone()
        } else {
            json!({"code":"document_validation_failed"})
        };
        p["notice"] = if populated(issue) {
            json!(format!(
                "{}{}已保留來源檔案，其他文件繼續處理。",
                issue["reason"].as_str().ok_or_else(invalid)?,
                issue["next_action"].as_str().ok_or_else(invalid)?
            ))
        } else {
            json!(
                "本件公文欄位或原文依據未通過驗證，已保留來源檔案，請人工確認；未產生或匯入未驗證的行程。其他文件繼續自動處理。"
            )
        };
        host.save("needs_review", p).await?;
        return Ok(false);
    }
    let mut result = reply["output"].clone();
    if let Some(retained) = retained {
        let mut check = validate;
        check["exports"] = retained.clone();
        host.op("retained", check)?;
        let mut files = retained.as_array().ok_or_else(invalid)?.clone();
        if let Some(added) = result["files"].as_array() {
            files.extend(added.clone());
        }
        result["files"] = json!(files);
        if !populated(&result["date_estimates"]) && !populated(&result["tracking_reminders"]) {
            result["complete"] = json!(false);
            result["calendar_ready"] = json!(false);
            result["status"] = json!("partial");
            let mut errors = result["errors"].as_array().cloned().unwrap_or_default();
            errors.push(json!(
                "本次未確認可推估的相對期限；既有 PDF／Word 已保留，未當成無行程完成。"
            ));
            result["errors"] = json!(errors);
        }
    }
    let complete = result["complete"].as_bool().ok_or_else(invalid)?;
    p["output"] = result.clone();
    if !complete && !partial_calendar(&result) {
        if !populated(&result["files"]) {
            return Err(invalid().into());
        }
        p["notice"] = json!(
            "文件處理尚有待核對項目，已確認完成的檔案已保留供下載；未匯入行事曆，不會自動重送未完成或結果不明的輸出。"
        );
        host.save("needs_review", p).await?;
        return Ok(false);
    }
    host.save("converted", p).await?;
    Ok(true)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    let run = async {
        let mut reader = io::BufReader::new(io::stdin()).lines();
        let job: Job = serde_json::from_str(&reader.next().ok_or_else(invalid)??)?;
        let catalog = OutputCatalog::from_env().await?;
        let (record, document_id, payload) =
            AutomaticRecord::load(catalog, job.owner, job.generation, job.task_id, &job.phase)
                .await?;
        let mut host = Host {
            input: reader,
            record,
        };
        let mut input = Input {
            document_id,
            payload,
            tracking: job.tracking,
        };
        let proceed = match job.phase.as_str() {
            "discovered" => download(&mut host, &mut input).await?,
            "downloaded" => analyze(&mut host, &mut input).await?,
            _ => return Err(invalid().into()),
        };
        host.send(&json!({"finished":proceed})).map(|_| ())
    }
    .await;
    if run.is_err() {
        eprintln!("Automatic EIP task could not complete.");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
