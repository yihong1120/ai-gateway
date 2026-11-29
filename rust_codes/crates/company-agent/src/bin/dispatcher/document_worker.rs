//! Execute an accepted upload from its saved WebUI turn under the queue lease.
use super::Engine;
use anyhow::{Result, ensure};
use document_workflow::{
    Result as WorkflowResult, calendar_rows,
    catalog::OutputCatalog,
    document_policy::UploadPolicy,
    export_reviewed_calendar,
    group_analysis::{Attachment, Input, Settings},
    photos, source_groups, webui_outputs as storage,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};
use tokio::sync::watch;

pub struct Worker {
    catalog: OutputCatalog,
    root: PathBuf,
    pub capacity: usize,
}
#[derive(Deserialize)]
struct Source {
    id: String,
    name: String,
    hash: Option<String>,
}
struct Snapshot {
    chat: String,
    requests: Vec<String>,
    sources: Vec<Source>,
    files: Vec<storage::SourcePin>,
    policy: UploadPolicy,
    limit: u64,
}

fn invalid(s: &str) -> Box<dyn std::error::Error + Send + Sync> {
    std::io::Error::other(s).into()
}
fn turn_sources(chat: &Value, request: &str) -> Option<Vec<String>> {
    let messages = chat.pointer("/history/messages")?;
    let assistant = messages.get(request)?;
    let user = messages.get(assistant["parentId"].as_str()?)?;
    if assistant["role"] != "assistant"
        || user["role"] != "user"
        || user["id"] != assistant["parentId"]
    {
        return None;
    }
    file_ids(&user["files"])
}
fn file_ids(files: &Value) -> Option<Vec<String>> {
    let mut ids = vec![];
    for file in files.as_array()? {
        let id = file["id"]
            .as_str()
            .or_else(|| file.pointer("/file/id")?.as_str())?;
        if !ids.iter().any(|s| s == id) {
            ids.push(id.to_owned());
        }
    }
    Some(ids)
}
pub(super) async fn active(engine: &Engine, owner: &str, id: &str) -> WorkflowResult<()> {
    let running:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM web_jobs WHERE owner=$1 AND id=$2 AND kind='document' AND status='running' AND NOT cancel_requested)")
        .bind(owner).bind(id).fetch_one(&engine.db).await?;
    if running {
        Ok(())
    } else {
        Err(invalid("公文工作已取消或中斷。"))
    }
}
pub(super) async fn finish(
    engine: &Engine,
    owner: &str,
    id: &str,
    status: &str,
    result: &Value,
) -> Result<()> {
    let progress = match status {
        "done" => "已完成，請查看結果與下載",
        "partial" => "部分完成，請查看成果與未完成原因",
        "error" => "公文處理未完成，請查看原因與已保留成果",
        _ => anyhow::bail!("invalid terminal state"),
    };
    let r=sqlx::query("UPDATE web_jobs SET status=$3, progress=$4, document_result=$5 WHERE owner=$1 AND id=$2 AND kind='document' AND status='running' AND NOT cancel_requested")
        .bind(owner).bind(id).bind(status).bind(progress).bind(result.to_string()).execute(&engine.db).await?;
    if r.rows_affected() == 0 {
        engine.stop_job(owner, id, true).await?;
    }
    Ok(())
}
impl Snapshot {
    async fn check_chat(&self, engine: &Engine, owner: &str) -> WorkflowResult<()> {
        let chat: Value =
            sqlx::query_scalar("SELECT chat::jsonb FROM chat WHERE id=$1 AND user_id=$2")
                .bind(&self.chat)
                .bind(owner)
                .fetch_optional(&engine.users)
                .await?
                .ok_or_else(|| invalid("無法讀取本人聊天室。"))?;
        let expected: HashSet<_> = self.sources.iter().map(|s| s.id.as_str()).collect();
        for request in &self.requests {
            // Normalised messages are authoritative on current WebUI. Older saved
            // chats can still contain the message graph solely in the chat JSON.
            let pair:Option<(String,Option<String>,Option<Value>)>=sqlx::query_as(
                "SELECT a.role,u.role,u.files::jsonb FROM chat_message a LEFT JOIN chat_message u ON u.chat_id=a.chat_id AND u.id=a.chat_id||'-'||a.parent_id
                 WHERE a.chat_id=$1 AND a.id=$1||'-'||$2")
                .bind(&self.chat).bind(request).fetch_optional(&engine.users).await?;
            let ids = match pair {
                Some((role, Some(parent), Some(files)))
                    if role == "assistant" && parent == "user" =>
                {
                    file_ids(&files)
                }
                Some(_) => None,
                None => turn_sources(&chat, request),
            };
            if ids.is_some_and(|ids| {
                ids.len() == expected.len() && ids.iter().all(|id| expected.contains(id.as_str()))
            }) {
                return Ok(());
            }
        }
        Err(invalid("聊天室訊息或附件已變更，無法繼續處理。"))
    }
    async fn authorize(
        &self,
        worker: &Worker,
        engine: &Engine,
        owner: &str,
        id: &str,
    ) -> WorkflowResult<String> {
        active(engine, owner, id).await?;
        self.check_chat(engine, owner).await?;
        if UploadPolicy::load(&engine.users, owner).await? != self.policy {
            return Err(invalid("公文處理器授權、計費身分或設定已變更。"));
        }
        for (source, file) in self.sources.iter().zip(&self.files) {
            storage::verify_pin(&engine.users, &worker.root, owner, &source.id, file).await?;
        }
        Ok(self.policy.subject.clone())
    }
}
fn generation_matches(source: &Source, file: &storage::OwnedSource) -> bool {
    // A stock upload may have a separate extraction hash. New submissions can pin the
    // byte digest instead. Legacy rows without either hash require an unchanged registry.
    source.hash == file.generation || source.hash.as_deref() == Some(&file.sha256)
}
fn valve(valves: &Value, key: &str, default: u64, min: u64, max: u64) -> WorkflowResult<u64> {
    valves
        .get(key)
        .map_or(Some(default), Value::as_u64)
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| invalid("公文來源處理上限無效。"))
}
impl Worker {
    pub async fn load() -> Result<Option<Self>> {
        if std::env::var_os("OFFICIAL_DOCUMENT_LITELLM_API_KEY").is_none_or(|s| s.is_empty()) {
            return Ok(None);
        }
        let capacity = std::env::var("DOCUMENT_MAX_CONCURRENT_JOBS")
            .unwrap_or_else(|_| "4".into())
            .parse()?;
        ensure!(
            (1..=32).contains(&capacity),
            "invalid document worker capacity"
        );
        Ok(Some(Self {
            catalog: OutputCatalog::from_env()
                .await
                .map_err(anyhow::Error::from_boxed)?,
            root: storage::uploads_root().map_err(anyhow::Error::from_boxed)?,
            capacity,
        }))
    }
    pub async fn execute(
        &self,
        engine: &Engine,
        owner: &str,
        id: &str,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<()> {
        let (chat,request,aliases,payload):(String,String,Vec<String>,Value)=sqlx::query_as(
            "SELECT chat,request_id,request_aliases,payload::jsonb FROM web_jobs WHERE owner=$1 AND id=$2 AND kind='document' AND status='running'")
            .bind(owner).bind(id).fetch_one(&engine.db).await?;
        let mut result = json!({"files":[],"answer":"","groups":[]});
        let outcome = if payload["operation"] == "document_continuation" {
            super::document_followup::execute(
                engine,
                &self.catalog,
                &self.root,
                owner,
                id,
                &payload,
            )
            .await
            .map(|_| None)
            .map_err(anyhow::Error::into_boxed_dyn_error)
        } else {
            self.upload(
                engine,
                owner,
                id,
                chat,
                std::iter::once(request).chain(aliases).collect(),
                &payload,
                &mut result,
                &mut cancel,
            )
            .await
            .map(Some)
        };
        if *cancel.borrow() {
            return engine.stop_job(owner, id, true).await;
        }
        match outcome {
            Ok(None) => Ok(()),
            Ok(Some(status)) => finish(engine, owner, id, status, &result).await,
            Err(error) => {
                let message = error.to_string();
                result["answer"] = json!(if message
                    .starts_with(|c: char| ('\u{3400}'..='\u{9fff}').contains(&c))
                {
                    message.chars().take(380).collect()
                } else {
                    "公文處理未完成，請核對來源附件與服務設定。".to_owned()
                });
                let status = if result["files"].as_array().unwrap().is_empty() {
                    "error"
                } else {
                    "partial"
                };
                finish(engine, owner, id, status, &result).await
            }
        }
    }
    async fn upload(
        &self,
        engine: &Engine,
        owner: &str,
        id: &str,
        chat: String,
        requests: Vec<String>,
        p: &Value,
        result: &mut Value,
        cancel: &mut watch::Receiver<bool>,
    ) -> WorkflowResult<&'static str> {
        let policy = UploadPolicy::load(&engine.users, owner).await?;
        if p["operation"] != "document"
            || !policy.accepts_revision(p["content_hash"].as_str().unwrap_or(""))
            || p["valves"] != policy.valves
        {
            return Err(invalid("公文處理設定或版本已更新，請另送新訊息。"));
        }
        let v = &policy.valves;
        let max_docs = valve(v, "max_batch_pdf_count", 10, 1, 10)?;
        let max_images = valve(v, "max_image_count", 10, 1, 30)?;
        let pdf_limit = valve(v, "max_pdf_size_mb", 30, 1, 100)? << 20;
        let image_limit = valve(v, "max_image_total_size_mb", 30, 1, 100)? << 20;
        let total_limit = valve(v, "max_batch_pdf_total_size_mb", 90, 1, 300)? << 20;
        let mut settings = Settings::from_valves(v)?;
        settings.pdf = true;
        settings.word = true;
        let sources: Vec<Source> = serde_json::from_value(p["sources"].clone())?;
        let mut seen = HashSet::new();
        if sources.is_empty()
            || sources.len() as u64 > max_docs.max(max_images)
            || sources
                .iter()
                .any(|s| s.id.is_empty() || !seen.insert(&s.id))
        {
            return Err(invalid("公文來源附件清單無效。"));
        }
        let mut pins = Snapshot {
            chat,
            requests,
            sources,
            files: vec![],
            policy,
            limit: pdf_limit.max(image_limit),
        };
        active(engine, owner, id).await?;
        pins.check_chat(engine, owner).await?;
        let temp = tempfile::tempdir()?;
        let mut files = vec![];
        let mut kinds = vec![];
        let mut total = 0u64;
        for (index, source) in pins.sources.iter().enumerate() {
            let file =
                storage::owned_source(&engine.users, &self.root, owner, &source.id, pins.limit)
                    .await?;
            if file.name != source.name || !generation_matches(source, &file) {
                return Err(invalid("本次附件已變更、刪除或不再屬於本人。"));
            }
            let ext = Path::new(&file.name)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let kind = source_groups::source_kind(
                &format!(".{ext}"),
                file.meta["content_type"].as_str().unwrap_or(""),
            )
            .ok_or_else(|| invalid("不支援的公文附件格式。"))?;
            total += file.bytes.len() as u64;
            if (kind == "image" && total > image_limit)
                || (kind != "image" && (file.bytes.len() as u64 > pdf_limit || total > total_limit))
            {
                return Err(invalid("整批公文附件超過處理上限。"));
            }
            kinds.push(Some(kind.to_string()));
            let suffix = match (kind, ext.as_str(), file.meta["content_type"].as_str()) {
                ("pdf", _, _) => "pdf",
                ("office", "doc" | "docx" | "odt", _) => ext.as_str(),
                ("office", _, Some("application/msword")) => "doc",
                ("office", _, Some("application/vnd.oasis.opendocument.text")) => "odt",
                ("office", _, _) => "docx",
                _ => "img",
            };
            let key = format!("S{}", index + 1);
            let path = temp.path().join(format!("{key}.{suffix}"));
            tokio::fs::write(&path, file.bytes).await?;
            pins.files.push(file.pin);
            files.push(Attachment {
                source_id: key,
                name: file.name,
                path,
            });
        }
        let (kind, _) = source_groups::admit(&kinds, max_docs as _, max_images as _)?;
        let mut ids = pins
            .sources
            .iter()
            .map(|f| f.id.clone())
            .collect::<Vec<_>>();
        let v = &pins.policy.valves;
        if kind == "image" {
            let order =
                photos::natural_order(&files.iter().map(|f| f.name.clone()).collect::<Vec<_>>());
            ids = order.iter().map(|i| ids[*i].clone()).collect();
            let path = temp.path().join("photos.pdf");
            let batch = photos::PhotoBatch {
                paths: order.iter().map(|i| files[*i].path.clone()).collect(),
                destination: path.clone(),
                max_bytes: image_limit,
                max_file_pixels: valve(
                    v,
                    "max_image_pixels_per_image",
                    20_000_000,
                    1_000_000,
                    50_000_000,
                )?,
                max_total_pixels: valve(
                    v,
                    "max_image_total_pixels",
                    80_000_000,
                    1_000_000,
                    100_000_000,
                )?,
                max_pages: max_images as _,
                max_pdf_mb: Some(pdf_limit >> 20),
            };
            tokio::task::spawn_blocking(move || {
                photos::render(&batch, document_workflow::heif::decode)
            })
            .await??;
            files = vec![Attachment {
                source_id: "S1".into(),
                name: "photos.pdf".into(),
                path,
            }];
        }
        pins.authorize(self, engine, owner, id).await?;
        self.catalog
            .discard_continuation(owner, &pins.chat, None)
            .await?;
        let input = Input {
            owner: owner.into(),
            job: id.into(),
            files,
        };
        let authorize = || pins.authorize(self, engine, owner, id);
        authorize().await?;
        let progress = |message: String| async move {
            sqlx::query("UPDATE web_jobs SET progress=$3 WHERE id=$1 AND owner=$2 AND status='running' AND NOT cancel_requested AND progress IS DISTINCT FROM $3")
                .bind(id).bind(owner).bind(message).execute(&engine.db).await?;
            Ok(())
        };
        let reports = tokio::select! {
            out=document_workflow::interactive_batch::run(&input,&settings,v,&self.catalog,&authorize,&progress)=>out?,
            _=cancel.changed()=>return Err(invalid("公文工作已取消或中斷。"))
        };
        if reports.groups.is_empty() && reports.warnings.is_empty() {
            return Err(invalid("沒有已驗證的公文可交付。"));
        }
        let mut warnings = reports.warnings;
        let mut rows = Vec::new();
        let mut csv_name = String::new();
        let mut csv_sources = HashSet::new();
        for (index, letter) in reports.groups.into_iter().enumerate() {
            let group_ids = if kind == "image" {
                ids.clone()
            } else {
                let aliases: HashSet<&str> = letter.source_ids.iter().map(String::as_str).collect();
                ids.iter()
                    .enumerate()
                    .filter(|(i, _)| aliases.contains(format!("S{}", i + 1).as_str()))
                    .map(|(_, id)| id.clone())
                    .collect()
            };
            let report = letter.report;
            let start = result["files"].as_array().unwrap().len();
            let mut group_warnings = report.warnings;
            for (part, output) in report.outputs.into_iter().enumerate() {
                authorize().await?;
                if *cancel.borrow() {
                    return Err(invalid("公文工作已取消或中斷。"));
                }
                let source = output
                    .source_id
                    .strip_prefix('S')
                    .and_then(|s| s.parse::<usize>().ok())
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| ids.get(n))
                    .ok_or_else(|| invalid("產出檔案來源超出本次附件。"))?;
                if csv_name.is_empty() {
                    csv_name = Path::new(&output.name)
                        .file_stem()
                        .and_then(|n| n.to_str())
                        .unwrap_or("公文")
                        .to_string();
                }
                let receipt = storage::receipt(
                    owner,
                    id,
                    source,
                    output.kind,
                    &output.name,
                    &format!("group:{index}:part:{part}"),
                    &output.bytes,
                );
                let mut file = storage::publish(
                    &engine.users,
                    &self.catalog,
                    &self.root,
                    &receipt,
                    output.mime,
                    &group_ids,
                    output.bytes,
                )
                .await?;
                if let Some(part) = letter.output_parts.get(&output.name) {
                    file["part"] = json!(part);
                }
                self.persist_file(engine, owner, id, result, file).await?;
            }
            progress(format!("正在核對第 {} 組公文的行事曆資料", index + 1)).await?;
            let reviewed = if letter.complete_context {
                tokio::select! {
                    out=calendar_rows::interactive(&report.analysis,report.sources,&report.document,v,&input,&settings,&self.catalog,&pins.policy.subject,&authorize)=>out,
                    _=cancel.changed()=>return Err(invalid("公文工作已取消或中斷。"))
                }
            } else {
                Err(invalid("此組缺少完整來源。"))
            };
            match reviewed {
                Ok(reviewed) => {
                    if !reviewed.rows.is_empty() {
                        csv_sources.extend(group_ids.iter().cloned());
                    }
                    rows.extend(reviewed.rows);
                    group_warnings.extend(reviewed.warnings);
                    group_warnings.extend(reviewed.notices);
                }
                Err(_) => group_warnings.push("行程未通過獨立核對，已保留這份公文的輸出。".into()),
            }
            let mut group_files = result["files"].as_array().unwrap()[start..].to_vec();
            for (prior, name, label) in letter.shared_outputs {
                let existing = result["groups"][prior]["files"]
                    .as_array()
                    .and_then(|files| files.iter().find(|f| f["name"] == name))
                    .ok_or_else(|| invalid("無法核對共用附件的交付收條。"))?;
                let mut file = existing.clone();
                file["part"] = json!(label);
                group_files.push(file);
            }
            let delivered = json!({"reference_number":letter.reference,"subject":report.document["subject"],"related_letters":letter.related_letters,"source_ids":letter.source_ids,"source_file_ids":group_ids,"complete_context":letter.complete_context,"files":group_files,"warnings":group_warnings});
            result["groups"].as_array_mut().unwrap().push(delivered);
            warnings.extend(group_warnings);
        }
        if !rows.is_empty() {
            authorize().await?;
            if *cancel.borrow() {
                return Err(invalid("公文工作已取消或中斷。"));
            }
            progress("正在彙整已確認行程並產生 CSV".into()).await?;
            let csv = export_reviewed_calendar(&rows)?;
            let csv_ids = ids
                .iter()
                .filter(|s| csv_sources.contains(*s))
                .cloned()
                .collect::<Vec<_>>();
            let name = format!("{csv_name}_行事曆.csv");
            let record = storage::receipt(
                owner,
                id,
                csv_ids.first().ok_or_else(|| invalid("缺少行事曆來源。"))?,
                "calendar_csv",
                &name,
                "calendar_csv",
                &csv,
            );
            let file = storage::publish(
                &engine.users,
                &self.catalog,
                &self.root,
                &record,
                "text/csv",
                &csv_ids,
                csv,
            )
            .await?;
            self.persist_file(engine, owner, id, result, file).await?;
        }
        result["warnings"] = json!(warnings);
        result["calendar_exported"] = json!(!rows.is_empty());
        result["grouped_report"] = json!(true);
        result["answer"] = json!(
            company_agent::document_answer::render(result, result["files"].as_array().unwrap())
                .ok_or_else(|| invalid("無法整理公文交付清單。"))?
        );
        Ok(if warnings.is_empty() {
            "done"
        } else {
            "partial"
        })
    }
    async fn persist_file(
        &self,
        engine: &Engine,
        owner: &str,
        id: &str,
        result: &mut Value,
        file: Value,
    ) -> WorkflowResult<()> {
        result["files"].as_array_mut().unwrap().push(file);
        sqlx::query("UPDATE web_jobs SET document_result=$3 WHERE owner=$1 AND id=$2 AND kind='document' AND status='running'")
            .bind(owner).bind(id).bind(result.to_string()).execute(&engine.db).await?;
        Ok(())
    }
}
