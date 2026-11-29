//! Native document-only work. The workbench reuses the signed-in browser's
//! WebUI session and the existing encrypted publication and model journals.
use super::*;
pub(super) mod background;
pub(crate) mod canary;
mod instruction;
pub(super) mod local_outputs;
mod manual_calendar;
use document_workflow::{
    group_analysis::{self, Attachment as Source, Input, Settings},
    receipts::OutputReceipt,
};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;

const FUNCTION: &str = "official_document_processor";
// Reviewed legacy WebUI policies. Treat locally edited Function source as a
// separate policy, including when the checkout was edited before building Rust.
const SUPPORTED_PIPES: [&str; 3] = [
    "91171c3eb039478794089b727cc3a668a26b7393ebaec313cb1a455030c4e652",
    "dc8cb879bc31323dbe4b1b6cb9ed7d54bdb1392b1024eb9d2e3e01db7afc9740",
    // Same Pipe and valves before the repository import refactor (10ad44b).
    "1f7924959f6af622d4b258e02a54e2af96dda82fc494f31809cfaabd47760088",
];

#[test]
fn known_webui_document_pipes_match_the_reviewed_sources() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for (path, expected) in [
        "../../../examples/openwebui/functions/official_document_processor_pipe.py",
        "host/official_document_processor_pipe.py",
    ]
    .into_iter()
    .zip(SUPPORTED_PIPES)
    {
        assert_eq!(digest(&std::fs::read(root.join(path)).unwrap()), expected);
    }
}
const LIMIT: usize = 100 * 1024 * 1024;
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn denied() -> Error {
    Error(403, "目前帳號未獲准使用此公文處理器。".into())
}
#[derive(Clone, Default)]
pub(super) struct Choice {
    pdf: bool,
    word: bool,
    calendar: bool,
    preview: bool,
    reminders: Vec<(String, String, i32, bool)>,
    clarification: Option<String>,
}
impl Choice {
    fn shortcut(text: &str) -> Option<Self> {
        let instruction = text
            .trim()
            .trim_end_matches(['。', '.'])
            .trim()
            .to_lowercase();
        let (pdf, word) = match instruction.as_str() {
            "" => {
                return Some(Self {
                    pdf: true,
                    word: true,
                    calendar: true,
                    ..Self::default()
                });
            }
            "只輸出 word" | "只輸出word" | "只輸出 docx" | "只輸出docx" | "word only" => {
                (false, true)
            }
            "只輸出 pdf" | "只輸出pdf" | "pdf only" => (true, false),
            "只輸出 pdf 和 word" | "只輸出 pdf 與 word" | "pdf and word only" => {
                (true, true)
            }
            _ => return None,
        };
        Some(Self {
            pdf,
            word,
            ..Self::default()
        })
    }
}
pub(super) struct Context {
    pub headers: HeaderMap,
    choice: Option<Choice>,
    pub subject: String,
    pub valves: Value,
}
async fn allowed(app: &App, h: &HeaderMap, owner: &str) -> Result<(String, Value)> {
    if app.owner(h).await? != owner {
        return Err(denied());
    }
    let (subject, valves) = policy(app.webui.as_ref().ok_or_else(Error::host)?, owner).await?;
    let mut model = Some(FUNCTION.to_owned());
    let mut seen = HashSet::new();
    while let Some(id) = model.take() {
        if !seen.insert(id.clone()) || seen.len() > 64 {
            return Err(denied());
        }
        let mut target = reqwest::Url::parse(&format!("{}/api/v1/models/model", app.base))
            .map_err(|_| Error::host())?;
        target.query_pairs_mut().append_pair("id", &id);
        let result = app
            .credentials(h, app.http.get(target))?
            .send()
            .await
            .map_err(|_| Error::host())?;
        if !result.status().is_success() {
            return Err(denied());
        }
        let meta: Value = result.json().await.map_err(|_| Error::host())?;
        if meta["id"] != id || meta["is_active"] != true {
            return Err(denied());
        }
        model = meta["base_model_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    Ok((subject, valves))
}
async fn policy(pool: &sqlx::PgPool, owner: &str) -> Result<(String, Value)> {
    let row = sqlx::query(
        r#"
        SELECT u.oauth::jsonb#>>'{oidc,sub}' AS sub, f.id AS function_id,
               f.valves::jsonb AS valves, f.content, f.is_active, f.type AS function_type
          FROM "user" u LEFT JOIN function f ON f.id=$2
         WHERE u.id=$1 AND u.role IN ('admin','user')
           AND jsonb_typeof(u.oauth::jsonb#>'{oidc,sub}')='string'
           AND NOT EXISTS(SELECT 1 FROM "user" x WHERE x.id<>u.id
                     AND x.oauth::jsonb#>>'{oidc,sub}'=u.oauth::jsonb#>>'{oidc,sub}')
       "#,
    )
    .bind(owner)
    .bind(FUNCTION)
    .fetch_optional(pool)
    .await
    .map_err(|_| Error::host())?
    .ok_or_else(denied)?;
    let subject: String = row.try_get("sub").map_err(|_| denied())?;
    if subject.trim() != subject || subject.is_empty() || subject.chars().count() > 255 {
        return Err(denied());
    }
    let installed: Option<String> = row.try_get("function_id").map_err(|_| Error::host())?;
    let valves = if installed.is_some() {
        let source: String = row.try_get("content").map_err(|_| denied())?;
        let enabled: bool = row.try_get("is_active").map_err(|_| denied())?;
        let kind: String = row.try_get("function_type").map_err(|_| denied())?;
        if !enabled
            || kind != "pipe"
            || !SUPPORTED_PIPES.contains(&digest(source.as_bytes()).as_str())
        {
            return Err(denied());
        }
        row.try_get::<Option<Value>, _>("valves")
            .map_err(|_| Error::host())?
            .unwrap_or_else(|| json!({}))
    } else {
        // WebUI allows some users to create workspace models. Only a model
        // administered by an active WebUI administrator can anchor this policy.
        let trusted = webui_identity::administrator_owns_model(pool, FUNCTION)
            .await
            .map_err(|_| Error::host())?;
        if !trusted {
            return Err(denied());
        }
        crate::document_policy::standalone_valves()?
    };
    Ok((subject, valves))
}
pub(super) async fn prepare(
    app: &App,
    h: &HeaderMap,
    owner: &str,
    instruction: &str,
) -> Result<Context> {
    let mut headers = HeaderMap::new();
    for k in [header::COOKIE, header::AUTHORIZATION] {
        if let Some(v) = h.get(&k) {
            headers.insert(k, v.clone());
        }
    }
    let (subject, valves) = allowed(app, &headers, owner).await?;
    Settings::from_valves(&valves)
        .map_err(|_| Error(503, "公文處理器設定無法執行所選作業。".into()))?;
    let planner = document_workflow::instruction_plan::Settings::from_valves(&valves)
        .map_err(|_| Error(503, "公文規劃器設定無效。".into()))?;
    let choice = Choice::shortcut(instruction);
    if !planner.enabled && choice.is_none() {
        return Err(Error::invalid(
            "目前未啟用自訂公文指令規劃，請使用預設輸出或指定 PDF／Word。",
        ));
    }
    if instruction.chars().count() > planner.max_input {
        return Err(Error::invalid("本次工作指令過長，請縮短後再試。"));
    }
    Ok(Context {
        headers,
        choice,
        subject,
        valves,
    })
}
struct Delivery<'a> {
    job: &'a str,
    owner: &'a str,
    part: &'a str,
    kind: &'a str,
    mime: &'a str,
    source: &'a str,
    name: &'a str,
    sources: &'a [String],
}
impl Delivery<'_> {
    async fn upload(
        &self,
        app: &App,
        h: &HeaderMap,
        record: &OutputReceipt,
        bytes: Vec<u8>,
    ) -> Result<()> {
        let file = reqwest::multipart::Part::bytes(bytes)
            .file_name(self.name.to_owned())
            .mime_str(self.mime)
            .map_err(|_| Error::host())?;
        let marker = json!({"native_eip_receipt":record.id});
        let form = reqwest::multipart::Form::new()
            .text("metadata", marker.to_string())
            .part("file", file);
        let url = format!("{}/api/v1/files/?process=false", app.base);
        let request = app.credentials(h, app.http.post(url))?.multipart(form);
        let response = request.send().await.map_err(|_| Error::host())?;
        if !response.status().is_success() {
            return Err(Error::host());
        }
        let entry: Value = response.json().await.map_err(|_| Error::host())?;
        let temporary = entry["id"]
            .as_str()
            .filter(|s| Uuid::parse_str(s).is_ok())
            .ok_or_else(Error::host)?;
        let current = app.owned_file(h, self.owner, temporary).await?;
        if current["filename"] != self.name
            || current["meta"]["file_hash"] != record.sha256
            || current["meta"]["size"] != record.size
            || current["meta"]["data"] != marker
        {
            return Err(Error::host());
        }
        let mut metadata = current["meta"].clone();
        metadata["data"] = json!({"generated_by":"official_document_processor_pipe","kind":self.kind,
                                  "source_file_id":self.source,"output_job_id":self.job});
        if self.kind == "calendar_csv" {
            metadata["calendar_csv_format"] = json!("netask-urlencoded-v1");
        }
        if !self.sources.is_empty() {
            metadata["eip_group_source_ids"] = json!(self.sources);
        }
        // Stock WebUI creates the backend object with a generated ID. Adopt that exact
        // record under the existing receipt's permanent public ID, leaving the backend
        // path and file ownership untouched. A failed compare never retries the upload.
        let updated = sqlx::query(
            r#"
            UPDATE file SET id=$1,meta=$2::json
             WHERE id=$3 AND user_id=$4 AND filename=$5 AND path=$6 AND meta::jsonb=$7::jsonb
        "#,
        )
        .bind(&record.id)
        .bind(metadata)
        .bind(temporary)
        .bind(self.owner)
        .bind(self.name)
        .bind(current["path"].as_str().ok_or_else(Error::host)?)
        .bind(&current["meta"])
        .execute(app.webui.as_ref().ok_or_else(Error::host)?)
        .await
        .map_err(|_| Error::host())?;
        if updated.rows_affected() != 1 {
            return Err(Error::host());
        }
        Ok(())
    }
    async fn verify(&self, app: &App, h: Option<&HeaderMap>, record: &OutputReceipt) -> Result<()> {
        let (metadata, bytes) = output_bytes(app, h, self.owner, &record.id).await?;
        let provenance = &metadata["meta"]["data"];
        if metadata["id"] != record.id
            || metadata["user_id"] != self.owner
            || metadata["meta"]["file_hash"] != record.sha256
            || metadata["meta"]["size"] != record.size
            || provenance["generated_by"] != "official_document_processor_pipe"
            || (!self.sources.is_empty()
                && metadata["meta"]["eip_group_source_ids"] != json!(self.sources))
            || bytes.len() as u64 != record.size
            || digest(&bytes) != record.sha256
            || metadata["filename"] != self.name
            || provenance["output_job_id"] != self.job
            || provenance["kind"] != self.kind
            || provenance["source_file_id"] != self.source
        {
            return Err(Error::host());
        }
        Ok(())
    }
    async fn publish(&self, app: &App, h: Option<&HeaderMap>, bytes: Vec<u8>) -> Result<String> {
        let identity = crate::calendar::native::python_json(&json!([
            self.owner,
            self.job,
            self.source,
            self.kind,
            self.name,
            self.part
        ]));
        let id = Uuid::new_v5(&Uuid::NAMESPACE_URL, identity.as_bytes()).to_string();
        let sha = digest(&bytes);
        let record = OutputReceipt {
            id: id.clone(),
            owner: self.owner.into(),
            state: "writing".into(),
            name: self.name.into(),
            sha256: sha.clone(),
            source: self.source.into(),
            kind: self.kind.into(),
            job: Some(self.job.into()),
            size: bytes.len() as _,
            path: None,
            revision: 0,
            projection_pending: false,
            review_required: false,
        };
        let (receipt, started) = app
            .catalog
            .begin_output(&record)
            .await
            .map_err(|_| Error::host())?;
        if receipt.name != record.name
            || receipt.sha256 != sha
            || receipt.kind != self.kind
            || receipt.source != self.source
            || receipt.job != record.job
            || receipt.size != record.size
        {
            return Err(Error::host());
        }
        if !matches!(receipt.state.as_str(), "writing" | "stored" | "unknown") {
            return Err(Error::host());
        }
        let saved = async {
            if started {
                match h {
                    Some(h) => self.upload(app, h, &record, bytes).await?,
                    None => local_outputs::store(app, self, &record, bytes).await?,
                }
            }
            self.verify(app, h, &record).await
        }
        .await;
        if receipt.state != "stored" {
            let state = if saved.is_ok() { "stored" } else { "unknown" };
            let marked = app
                .catalog
                .mark_output(&receipt, state)
                .await
                .map_err(|_| Error::host())?
                .ok_or_else(Error::host)?;
            if marked.state != state {
                return Err(Error::host());
            }
        }
        saved?;
        Ok(id)
    }
}
pub(super) async fn run(
    app: &App,
    owner: &str,
    job: &str,
    generation: &str,
    plan: &Value,
    current: &mut Value,
    ctx: &Context,
) -> Result<()> {
    let check = || async {
        let link = app.link(owner).await?;
        if link.generation != generation {
            return Err(Error::stale());
        }
        let (sub, valves) = allowed(app, &ctx.headers, owner).await?;
        if sub != ctx.subject || valves != ctx.valves {
            return Err(denied());
        }
        app.live.current(app, owner, &link).await
    };
    let mut settings = Settings::from_valves(&ctx.valves).map_err(|_| Error::host())?;
    let choice = match ctx.choice.clone() {
        Some(choice) => choice,
        None => {
            current["progress"] = json!("正在規劃本次附件的輸出。");
            record(app, owner, job, current).await?;
            let result = instruction::resolve(app, owner, job, generation, plan, ctx, check).await;
            match result {
                Ok(choice) => choice,
                Err(error) => {
                    current["status"] = json!("error");
                    current["progress"] = json!("文件工作未執行，點此查看原因。");
                    current["errors"] = json!([error.1]);
                    current["result"] = current["errors"][0].clone();
                    return record(app, owner, job, current).await;
                }
            }
        }
    };
    if let Some(question) = &choice.clarification {
        current["status"] = json!("attention");
        current["progress"] = json!(question);
        current["warnings"] = json!([question]);
        return record(app, owner, job, current).await;
    }
    if choice.calendar {
        settings.automatic_calendar(false);
    }
    settings.pdf = choice.pdf;
    settings.word = choice.word;
    let review = generate(
        app,
        owner,
        job,
        plan,
        current,
        &settings,
        Progress::Manual {
            headers: &ctx.headers,
            generation,
            choice: &choice,
            valves: &ctx.valves,
        },
        &ctx.subject,
        check,
    )
    .await?;
    let review = choice.calendar && review;
    current["status"] = json!(if review { "partial" } else { "done" });
    current["progress"] = json!(if review {
        "部分完成，請查看待核對的行程。"
    } else {
        "已完成，請查看處理結果。"
    });
    current["result"] = current["progress"].clone();
    if !choice.calendar {
        current["notices"] = json!(["已依本次指令產生文件。"]);
    }
    record(app, owner, job, current).await
}

async fn output_bytes(
    app: &App,
    headers: Option<&HeaderMap>,
    owner: &str,
    id: &str,
) -> Result<(Value, Vec<u8>)> {
    match headers {
        Some(h) => app.file_bytes(h, owner, id, LIMIT).await,
        None => local_outputs::read(app, owner, id).await,
    }
}

enum Progress<'a> {
    Manual {
        headers: &'a HeaderMap,
        generation: &'a str,
        choice: &'a Choice,
        valves: &'a Value,
    },
    Automatic {
        record: &'a document_workflow::automatic::AutomaticRecord,
        pid: i32,
        payload: &'a Value,
        valves: &'a Value,
        detail: &'a Value,
    },
}
fn copy_calendar_results(current: &Value, target: &mut Value) {
    for key in [
        "import",
        "calendar_project_assignments",
        "calendar_attachments",
        "calendar_reconciliation",
        "notices",
    ] {
        if let Some(value) = current.get(key) {
            target[key] = value.clone();
        }
    }
}

impl Progress<'_> {
    async fn save(&self, app: &App, owner: &str, job: &str, current: &Value) -> Result<()> {
        match self {
            Self::Manual { .. } => record(app, owner, job, current).await,
            Self::Automatic {
                record,
                pid,
                payload,
                ..
            } => {
                let mut updated = (*payload).clone();
                updated["source_ids"] = current["source_ids"].clone();
                copy_calendar_results(current, &mut updated);
                updated["output"] = background::output_progress(current, false);
                (*record)
                    .clone()
                    .checkpoint_delivery(*pid, "processing", &updated)
                    .await
                    .map_err(|_| Error::stale())
            }
        }
    }
}

async fn generate<F, Fut>(
    app: &App,
    owner: &str,
    job: &str,
    plan: &Value,
    current: &mut Value,
    settings: &Settings,
    progress: Progress<'_>,
    subject: &str,
    check: F,
) -> Result<bool>
where
    F: Fn() -> Fut + Sync,
    Fut: Future<Output = Result<Arc<Session>>> + Send,
{
    let headers = match &progress {
        Progress::Manual { headers, .. } => Some(*headers),
        Progress::Automatic { .. } => None,
    };
    let mut review_calendar = false;
    let scratch = tempfile::Builder::new()
        .prefix("native-eip-job-")
        .tempdir()?;
    let mut groups = Vec::<(String, Vec<(Source, String, String)>)>::new();
    let mut total = 0usize;
    for (i, item) in plan["selected"]
        .as_array()
        .ok_or_else(Error::stale)?
        .iter()
        .enumerate()
    {
        let session = check().await?;
        let field = |k: &str| item[k].as_str().ok_or_else(Error::stale);
        let id = item["document"]["id"].as_str().ok_or_else(Error::stale)?;
        let folder = item["document"]["folder"]
            .as_str()
            .ok_or_else(Error::stale)?;
        let name = field("name")?;
        let uri = field("url")?;
        let ext = std::path::Path::new(name)
            .extension()
            .and_then(|v| v.to_str())
            .ok_or_else(Error::stale)?
            .to_lowercase();
        if !matches!(ext.as_str(), "pdf" | "docx" | "doc" | "odt") {
            return Err(Error::stale());
        }
        let data = session
            .document_attachment(id, folder, name, uri, LIMIT)
            .await
            .map_err(|_| Error::stale())?;
        total += data.len();
        if total > 300 * 1024 * 1024 {
            return Err(Error::invalid("整批附件過大。"));
        }
        check().await?;
        let path = scratch.path().join(format!("input-{i}.{ext}"));
        tokio::fs::write(&path, &data).await?;
        drop(data);
        let normalized = document_workflow::office::normalize(&path, Some(LIMIT as u64))
            .await
            .map_err(|_| Error::host())?;
        let name = std::path::Path::new(name)
            .with_extension("pdf")
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(Error::stale)?
            .to_owned();
        let pdf = tokio::fs::read(&normalized.path).await?;
        let fingerprint = digest(&pdf);
        let pinned = scratch.path().join(format!("source-{i}.pdf"));
        tokio::fs::write(&pinned, &pdf).await?;
        let delivery = Delivery {
            owner,
            job,
            source: "",
            kind: "eip_source",
            mime: "application/pdf",
            part: uri,
            name: &name,
            sources: &[],
        };
        check().await?;
        let file = delivery.publish(app, headers, pdf).await?;
        if !groups.iter().any(|(k, _)| k == id) {
            groups.push((id.to_owned(), vec![]));
        }
        let group = &mut groups.iter_mut().find(|(k, _)| k == id).unwrap().1;
        group.push((
            Source {
                path: pinned,
                name,
                source_id: format!("S{}", group.len() + 1),
            },
            file.clone(),
            fingerprint,
        ));
        current["source_ids"]
            .as_array_mut()
            .ok_or_else(Error::host)?
            .push(json!(file));
        progress.save(app, owner, job, current).await?;
    }
    let mut files = vec![];
    current["files"] = json!([]);
    let mut collected = manual_calendar::Collected::default();
    for (group_index, (group_doc, group)) in groups.into_iter().enumerate() {
        let mut pins = vec![];
        let mut inputs = vec![];
        for (s, id, sha) in group {
            inputs.push(s);
            pins.push((id, sha));
        }
        let authorize = || async {
            check().await.map_err(|_| "文件使用權已變更。")?;
            for (id, sha) in &pins {
                let (_, data) = output_bytes(app, headers, owner, id)
                    .await
                    .map_err(|_| "無法確認本人文件來源。")?;
                if digest(&data) != *sha {
                    return Err("來源已變更。".into());
                }
            }
            Ok(subject.to_owned())
        };
        let input = Input {
            owner: owner.into(),
            job: job.into(),
            files: inputs,
        };
        let report = group_analysis::run(&input, settings, &app.catalog, authorize)
            .await
            .map_err(|_| Error::host())?;
        review_calendar |= !report.warnings.is_empty() || !report.analysis["events"].is_array();
        if headers.is_none() {
            if let Some(events) = report.analysis["events"].as_array() {
                current["calendar_pending"] = json!(events);
            }
            current["warnings"] = json!(report.warnings);
        }
        let group_ids = pins.iter().map(|p| p.0.clone()).collect::<Vec<_>>();
        for output in report.outputs {
            authorize().await.map_err(|_| denied())?;
            let index = input
                .files
                .iter()
                .position(|s| s.source_id == output.source_id)
                .ok_or_else(Error::host)?;
            let d = Delivery {
                owner,
                job,
                source: &pins[index].0,
                kind: output.kind,
                mime: output.mime,
                part: "",
                name: &output.name,
                sources: &group_ids,
            };
            let id = d.publish(app, headers, output.bytes).await?;
            files.push(json!({"id":id,"name":output.name,"kind":output.kind,"url":format!("/api/v1/files/{id}/content?attachment=true")}));
            current["files"] = json!(files);
            progress.save(app, owner, job, current).await?;
        }
        if let Progress::Manual { choice, valves, .. } = &progress
            && choice.calendar
        {
            let folder = plan["selected"]
                .as_array()
                .and_then(|items| {
                    items
                        .iter()
                        .find(|item| item["document"]["id"] == group_doc)
                })
                .and_then(|item| item["document"]["folder"].as_str())
                .ok_or_else(Error::stale)?;
            let detail = check()
                .await?
                .document_detail(&group_doc, folder)
                .await
                .map_err(|_| Error::stale())?;
            collected.pins.extend(pins.clone());
            collected.warnings.extend(report.warnings);
            if report.analysis["events"].is_array() {
                let calendar = document_workflow::calendar_rows::automatic(
                    &report.analysis,
                    report.sources,
                    &report.document,
                    valves,
                    &input,
                    settings,
                    &app.catalog,
                    &detail,
                    subject,
                    &authorize,
                )
                .await;
                match calendar {
                    Ok(mut result) => {
                        for estimate in &mut result.date_estimates {
                            estimate["group_index"] = json!(group_index + 1);
                        }
                        collected.estimates.extend(result.date_estimates);
                        collected.rows.extend(result.rows);
                        collected.warnings.extend(result.warnings);
                        collected.notices.extend(result.notices);
                    }
                    Err(_) => collected
                        .warnings
                        .push("這組公文的行程未通過獨立核對。".into()),
                }
            } else {
                collected
                    .warnings
                    .push("這組公文尚無完整的行程判讀。".into());
            }
            continue;
        }
        if let Progress::Automatic {
            record,
            valves,
            detail,
            ..
        } = &progress
            && !review_calendar
            && !current["calendar_pending"]
                .as_array()
                .is_some_and(Vec::is_empty)
        {
            if files.len() != 2 * group_ids.len() {
                return Ok(true);
            }
            let mut calendar = document_workflow::calendar_rows::automatic(
                &report.analysis,
                report.sources,
                &report.document,
                valves,
                &input,
                settings,
                &app.catalog,
                detail,
                subject,
                &authorize,
            )
            .await
            .map_err(|_| Error::invalid("行程未通過原文與語意核對，請檢查已保留的文件。"))?;
            for audit in calendar
                .date_estimates
                .iter_mut()
                .chain(&mut calendar.tracking_reminders)
            {
                audit["group_index"] = json!(group_index + 1);
            }
            current["date_estimates"] = json!(calendar.date_estimates);
            current["tracking_reminders"] = json!(calendar.tracking_reminders);
            current["notices"] = json!(calendar.notices);
            if !calendar.warnings.is_empty() {
                current["warnings"] = json!(calendar.warnings);
                return Ok(true);
            }
            if !calendar.rows.is_empty() {
                let duration = std::env::var("EIP_CALENDAR_DEFAULT_DURATION_MINUTES")
                    .unwrap_or_else(|_| "60".into())
                    .parse()
                    .map_err(|_| Error::invalid("行事曆預留時間設定錯誤。"))?;
                let csv = document_workflow::export_eip_csv(&calendar.rows, duration)
                    .map_err(|_| Error::invalid("行事曆 CSV 驗證失敗。"))?;
                let source = &group_ids[0];
                let d = Delivery {
                    owner,
                    job,
                    source,
                    kind: "calendar_csv",
                    mime: "text/csv",
                    part: "",
                    name: "公文行事曆.csv",
                    sources: &group_ids,
                };
                authorize().await.map_err(|_| denied())?;
                let id = d.publish(app, None, csv.clone()).await?;
                let pdf_outputs = files.clone();
                files.push(json!({"id":id,"name":d.name,"kind":d.kind,"url":format!("/api/v1/files/{id}/content?attachment=true")}));
                current["files"] = json!(files);
                current["csv_ids"] = json!([id]);
                progress.save(app, owner, job, current).await?;
                let attachments = if record
                    .attach_renamed_pdf()
                    .await
                    .map_err(|_| Error::stale())?
                {
                    let session = check().await?;
                    Some(
                        crate::calendar::attachments::AttachmentPlan::prepare(
                            app,
                            owner,
                            job,
                            &pdf_outputs,
                            &group_ids,
                            &session,
                        )
                        .await?,
                    )
                } else {
                    None
                };
                let calendar_check = || async {
                    authorize().await.map_err(|_| denied())?;
                    if record
                        .attach_renamed_pdf()
                        .await
                        .map_err(|_| Error::stale())?
                        != attachments.is_some()
                    {
                        return Err(Error::stale());
                    }
                    check().await
                };
                let reviewer = document_workflow::calendar_reconciliation::Reviewer {
                    valves,
                    job: &input,
                    subject,
                    catalog: &app.catalog,
                };
                let imported = crate::calendar::automatic::import(
                    app,
                    owner,
                    &id,
                    &csv,
                    &group_ids,
                    &reviewer,
                    &calendar_check,
                )
                .await?;
                current["calendar_project_assignments"] = imported["project_assignments"].clone();
                current["calendar_reconciliation"] = imported["reconciliation"].clone();
                current["import"] =
                    json!({"created":imported["created"],"skipped":imported["skipped"]});
                progress.save(app, owner, job, current).await?;
                if let Some(plan) = &attachments {
                    current["calendar_attachments"] = plan
                        .deliver(
                            app,
                            owner,
                            record,
                            imported["events"].as_array().ok_or_else(Error::host)?,
                            &calendar_check,
                        )
                        .await?;
                }
            }
            current["calendar_pending"] = json!([]);
            progress.save(app, owner, job, current).await?;
        }
    }
    if let Progress::Manual {
        headers,
        generation,
        choice,
        ..
    } = progress
        && choice.calendar
    {
        check().await?;
        let review = collected
            .finish(
                app, owner, job, headers, generation, choice, current, &check,
            )
            .await?;
        return Ok(review || review_calendar);
    }
    Ok(review_calendar)
}
