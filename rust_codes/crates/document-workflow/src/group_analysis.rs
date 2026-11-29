//! Analyze one server-selected EIP attachment group. File paths, stable owner, job,
//! installed valves and grant callbacks are supplied by the authenticated workbench.
pub use crate::activity::activity;
use crate::{
    Result,
    analysis_registry::{CORRUPT, Reservation, cache_key},
    catalog::OutputCatalog,
    grounding, invalid, long_source, model_transport,
    ocr::{self, ReadSettings},
    office,
    semantic_review::{self, Source},
    source_groups, word,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, future::Future, path::PathBuf, sync::LazyLock};
use unicode_normalization::UnicodeNormalization;

pub(crate) static CONTRACT: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("group_analysis_contract.json"))
        .expect("group analysis contract")
});
static VALIDATOR: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
    jsonschema::draft202012::new(&CONTRACT["schema"]).expect("group analysis schema")
});

pub(crate) static AUTOMATIC_PROMPTS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("automatic_calendar_prompts.json"))
        .expect("bundled automatic EIP prompts")
});

pub struct Attachment {
    pub source_id: String,
    pub name: String,
    pub path: PathBuf,
}
pub struct Input {
    pub owner: String,
    pub job: String,
    pub files: Vec<Attachment>,
}
pub struct Settings {
    pub pdf: bool,
    pub word: bool,
    personal_group: Option<usize>,
    pub(crate) automatic_tracking: Option<bool>,
    cache: bool,
    pub(crate) read: ReadSettings,
    pub(crate) model: String,
    pub(crate) effort: String,
    pub(crate) tokens: u64,
    pub(crate) timeout: u64,
    pub(crate) events: u64,
    pub(crate) window_chars: usize,
    pub(crate) total_bytes: u64,
    pub(crate) total_pages: usize,
    pub(crate) count: usize,
}
impl Settings {
    /// Select the automatic EIP prompts, including follow-up work only for an opted-in identity.
    pub fn automatic_calendar(&mut self, tracking: bool) {
        self.automatic_tracking = Some(tracking);
        self.read.large_sources = true;
    }

    pub(crate) fn calendar_review(
        &self,
        prepared: crate::semantic_review::Prepared,
        schema: Value,
        subject: &str,
    ) -> Result<model_transport::Request> {
        let message = prepared.message.to_string();
        if message.chars().count() > self.read.max_source_chars * 2 + 4096
            || prepared.message["events"]
                .as_array()
                .is_some_and(|events| events.len() as u64 > self.events)
        {
            return Err(invalid("行事曆核對超過本次允許範圍，請分批處理。"));
        }
        let spec = serde_json::from_value(json!({
            "purpose":"analysis", "model": self.model, "developer":prepared.prompt, "message":message,
            "source":"paddle_layout_ocr", "schema":schema,
            "effort":self.effort, "tokens":self.tokens, "timeout":self.timeout, "explicit_tokens":true
        }))?;
        model_transport::Request::prepare(spec, Some(subject)).map_err(invalid)
    }
    /// Values come from the installed canonical Function, including its model policy.
    pub fn from_valves(v: &Value) -> Result<Self> {
        Self::load(v, None)
    }
    /// The paid MCP executor owns its model route and may use an uncached document policy.
    pub fn for_personal_job(v: &Value, group: usize) -> Result<Self> {
        Self::load(v, Some(group))
    }
    fn load(v: &Value, personal_group: Option<usize>) -> Result<Self> {
        let v = v.as_object().ok_or_else(|| invalid("公文設定格式無效。"))?;
        let number = |k: &str, default: u64, min: u64, max: u64| -> Result<u64> {
            v.get(k)
                .map_or(Some(default), Value::as_u64)
                .filter(|n| (min..=max).contains(n))
                .ok_or_else(|| invalid("公文設定超出允許範圍。"))
        };
        let string = |k: &str, default: &str| -> Result<String> {
            v.get(k)
                .map_or(Some(default), Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| invalid("公文設定格式無效。"))
        };
        let model = string("cloud_ocr_text_model", "gemini-3.8-flash")?;
        let effort = string("cloud_ocr_text_reasoning_effort", "low")?;
        let cache = v
            .get("document_analysis_cache_enabled")
            .map_or(Some(true), Value::as_bool)
            .ok_or_else(|| invalid("公文快取設定無效。"))?;
        if personal_group.is_none()
            && (!matches!(
                model.as_str(),
                "gemini-3.5-flash-lite"
                    | "gemini-3.8-flash"
                    | "gemini-4-argon"
                    | "Kimi-K2.5"
                    | "Kimi-K2.6"
                    | "grok-4.6"
                    | "DeepSeek-V4-Flash"
                    | "DeepSeek-V4-Pro"
            ) || !matches!(effort.as_str(), "low" | "medium" | "high")
                || !cache)
        {
            return Err(invalid("原生公文判讀需要已啟用的判讀收據及官方文件設定。"));
        }
        let paddle_url = string("paddleocr_vl_base_url", "http://127.0.0.1:8113")?;
        ocr::paddle_endpoint(&paddle_url)?;
        Ok(Self {
            personal_group,
            automatic_tracking: None,
            cache,
            pdf: false,
            word: false,
            model,
            effort,
            read: ReadSettings {
                paddle_url,
                max_pdf_size_mb: number("max_pdf_size_mb", 30, 1, 100)? as _,
                max_pdf_pages: number("max_pdf_pages", 60, 1, 100)? as _,
                ocr_chunk_pages: number("ocr_chunk_pages", 3, 1, 10)? as _,
                max_ocr_pages: number("max_ocr_pages", 10, 1, 30)? as _,
                max_new_tokens: number("paddleocr_vl_max_new_tokens", 4096, 256, 8192)? as _,
                timeout_seconds: number("paddleocr_vl_timeout_seconds", 120, 15, 900)?,
                max_source_chars: number(
                    "cloud_ocr_text_max_input_characters",
                    80000,
                    2000,
                    200000,
                )? as _,
                large_sources: personal_group.is_some()
                    || v.get("eip_large_sources")
                        .map_or(Some(false), Value::as_bool)
                        .ok_or_else(|| invalid("完整分段處理設定無效。"))?,
            },
            window_chars: number("eip_source_window_characters", 12000, 2000, 80000)? as usize,
            events: number("cloud_max_events", 20, 1, 20)?,
            tokens: number("cloud_ocr_text_max_output_tokens", 3000, 512, 6000)?,
            timeout: number("cloud_ocr_text_timeout_seconds", 120, 30, 300)?,
            total_bytes: number("max_batch_pdf_total_size_mb", 90, 1, 300)? * 1024 * 1024,
            total_pages: number("max_batch_pdf_total_pages", 100, 1, 100)? as _,
            count: number("max_batch_pdf_count", 10, 1, 10)? as _,
        })
    }
}
pub struct Output {
    pub source_id: String,
    pub source_name: String,
    pub name: String,
    pub bytes: Vec<u8>,
    pub kind: &'static str,
    pub mime: &'static str,
    /// Set only when the entire emitted PDF matches the exact bytes used for normalisation/OCR.
    pub pdf_reading_sha256: Option<String>,
}
pub struct Report {
    pub warnings: Vec<String>,
    pub document: Value,
    pub analysis: Value,
    pub sources: Vec<Source>,
    pub outputs: Vec<Output>,
}

pub(crate) fn metadata_text(text: &str) -> Result<String> {
    static GAP: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
        fancy_regex::Regex::new(
            r"(?<=[\u3400-\u9fff「」『』（）])[ \t]+(?=[\u3400-\u9fff「」『』（）])",
        )
        .unwrap()
    });
    let text = ocr::reflow(&semantic_review::clean(text, 0)?.nfc().collect::<String>());
    Ok(GAP.replace_all(&text, "").into_owned())
}
pub(crate) fn clean_name(s: &str) -> String {
    static INVALID: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"[\x00-\x1f<>:"/\\|?*\x7f\s]+"#).unwrap());
    let v = INVALID.replace_all(s, " ");
    let s = v.trim_matches([' ', '.', '_']);
    if s.is_empty() {
        "未命名".into()
    } else {
        s.into()
    }
}
pub(crate) fn truncate(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim_end_matches([' ', '.', '_'])
}
pub(crate) fn stem(doc: &Value, suffix: &str) -> String {
    static BOUNDARY: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[\p{Po}\pZ]").unwrap());
    let number = clean_name(doc["reference_number"].as_str().unwrap_or_default());
    let prefix = format!(
        "{}_{}_",
        doc["issued"]["compact_roc"].as_str().unwrap_or_default(),
        truncate(&number, 72)
    );
    let budget = 200 - prefix.len() - suffix.len() - 5;
    let original = doc["subject"].as_str().unwrap_or_default();
    let mut title = if original.chars().count() > 32 {
        doc["filename_subject"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(original)
    } else {
        original
    }
    .to_owned();
    for term in doc["filename_keywords"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| s.contains('/'))
    {
        let mut converted = String::new();
        let mut cursor = 0;
        for (i, _) in title.match_indices(term) {
            if grounding::matches_at(&title, term, i) {
                converted.push_str(&title[cursor..i]);
                converted.push_str(&term.replace('/', "／"));
                cursor = i + term.len();
            }
        }
        converted.push_str(&title[cursor..]);
        title = converted;
    }
    let mut title = clean_name(&title);
    if title.chars().count() > 32 || title.len() > budget {
        if title.chars().count() > 32 {
            title = title.chars().take(31).collect();
        }
        let p = truncate(&title, budget.saturating_sub('…'.len_utf8()));
        let min = (p.len() * 6 / 10).max(1);
        let p = BOUNDARY
            .find_iter(p)
            .filter_map(|m| {
                let s = p[..m.start()].trim_end_matches([' ', '.', '_']);
                (s.len() >= min).then_some(s)
            })
            .last()
            .unwrap_or(p);
        title = format!("{p}…");
    }
    format!("{prefix}{title}{suffix}")
}

/// The grant verifies current source ownership/generation, admission to this
/// Function and the active WebUI billing subject. Re-run it after lock waits.
pub async fn run<F, Fut>(
    input: &Input,
    settings: &Settings,
    catalog: &OutputCatalog,
    authorize: F,
) -> Result<Report>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let base = std::env::var("OFFICIAL_DOCUMENT_LITELLM_BASE_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:4000/v1".into());
    let identity = json!([
        "document-service",
        base.trim().trim_end_matches('/'),
        settings.model,
        settings.effort,
        settings.tokens
    ]);
    run_with_model(input, settings, catalog, authorize, identity, &settings.model, |prompt,message,schema,subject| {
        let spec=serde_json::from_value(json!({"purpose":"analysis","model":settings.model,"developer":prompt,"message":message,"source":"paddle_layout_ocr","schema":schema,"tokens":settings.tokens,"timeout":settings.timeout,"effort":settings.effort}))?;
        let req=model_transport::Request::prepare(spec,Some(&subject)).map_err(invalid)?;
        Ok(async move { Ok(req.execute().await) })
    }).await
}

/// Run the same bounded extraction and grounding pipeline with the caller's model and billing identity.
/// Preparation happens before the send boundary so failures there release the reservation.
pub async fn run_with_model<F, A, M, R>(
    input: &Input,
    settings: &Settings,
    catalog: &OutputCatalog,
    authorize: F,
    identity: Value,
    model: &str,
    prepare: M,
) -> Result<Report>
where
    F: Fn() -> A,
    A: Future<Output = Result<String>>,
    M: Fn(String, String, Value, String) -> Result<R>,
    R: Future<Output = Result<Value>>,
{
    if input.owner.is_empty()
        || input.job.is_empty()
        || input.files.is_empty()
        || input.files.len() > settings.count
        || input
            .files
            .iter()
            .enumerate()
            .any(|(i, f)| f.source_id != format!("S{}", i + 1))
    {
        return Err(invalid("附件分組與本次選取不符，請重新查詢。"));
    }
    let subject = authorize().await?;
    if !model_transport::subject_ok(&subject) {
        return Err(invalid("公文計費身分無效。"));
    }
    let mut revisions = Vec::new();
    let mut files = Vec::new();
    let mut sources = Vec::new();
    let mut views = Vec::new();
    let mut total = 0;
    let mut pages = 0;
    let mut chars = 0;
    for file in &input.files {
        let limit = settings.read.max_pdf_size_mb as u64 * 1024 * 1024;
        let pdf = office::normalize_for_read(&file.path, Some(limit)).await?;
        let original = tokio::fs::read(&file.path).await?;
        total += tokio::fs::metadata(&pdf.path)
            .await?
            .len()
            .max(original.len() as u64);
        pages += ocr::pdf_page_count(&pdf.path)
            .await?
            .ok_or_else(|| invalid("無法確認公文頁數。"))?;
        if total > settings.total_bytes || pages > settings.total_pages {
            return Err(invalid("整批公文大小或頁數超過處理上限。"));
        }
        revisions.push(format!("{:x}", Sha256::digest(&original)));
        let normalized_hash = if settings.pdf {
            Some(format!(
                "{:x}",
                Sha256::digest(tokio::fs::read(&pdf.path).await?)
            ))
        } else {
            None
        };
        let read = ocr::read_document(&pdf.path, &settings.read).await?;
        chars += read.text.chars().count();
        if !settings.read.large_sources && chars > settings.read.max_source_chars {
            return Err(invalid(
                "整組原文超過雲端輸入上限，未截斷送出；請啟用完整分段處理。",
            ));
        }
        let source = source_groups::Source {
            id: file.source_id.clone(),
            lines: read
                .text
                .split(['\n', '\u{85}', '\u{2028}', '\u{2029}'])
                .map(String::from)
                .collect(),
            structural_lines: read.structural_lines.into_iter().collect(),
        };
        let lines = source
            .lines
            .iter()
            .enumerate()
            .filter(|(i, s)| {
                !s.trim().is_empty()
                    && !(source.structural_lines.contains(&(i + 1))
                        && matches!(s.trim(), "<ocr-block>" | "</ocr-block>"))
            })
            .map(|(i, s)| json!([i + 1, s]))
            .collect::<Vec<_>>();
        views.push(json!({"source_id":source.id,"name":format!("{}.pdf",source.id),"lines":lines}));
        files.push((pdf, read.kind, normalized_hash));
        sources.push(source);
    }
    let mut prompt = CONTRACT["prompt"]
        .as_str()
        .unwrap()
        .replace("{{max_events}}", &settings.events.to_string());
    if let Some(tracking) = settings.automatic_tracking {
        prompt.push_str(AUTOMATIC_PROMPTS["relative"].as_str().unwrap());
        if tracking {
            prompt.push_str(AUTOMATIC_PROMPTS["tracking"].as_str().unwrap());
        }
    }
    let scope = format!("http://eip.jiedar.com.tw:{}", catalog.schema);
    let analyse = |prompt: String, message: String, window: Option<Vec<String>>| {
        let (stage, schema, wire_schema) = if window.is_some() {
            (
                "source-evidence",
                &*long_source::SCHEMA,
                &*long_source::SCHEMA,
            )
        } else {
            (
                "document-group",
                &CONTRACT["schema"],
                &CONTRACT["wire_schema"],
            )
        };
        let valid = move |v: &Value| match &window {
            Some(ids) => long_source::acknowledge(v, ids).is_ok(),
            None => VALIDATOR.is_valid(v),
        };

        let key = cache_key(
            &scope,
            stage,
            vec![
                json!(revisions),
                json!("paddle_layout_ocr"),
                json!(message),
                json!(prompt),
                schema.clone(),
                Value::Null,
                identity.clone(),
            ],
        );
        let scope = &scope;
        let authorize = &authorize;
        let subject = &subject;
        let prepare = &prepare;
        async move {
            if authorize().await? != *subject {
                return Err(invalid("公文計費身分已變更。"));
            }
            let reservation = if settings.cache {
                Some(catalog.reserve_analysis(scope, &key).await?)
            } else {
                None
            };
            let lease = match reservation {
                Some(Reservation::Ready(value)) => {
                    if !valid(&value) {
                        return Err(invalid(CORRUPT));
                    }
                    catalog
                        .analysis_use(scope, &key, &input.owner, &input.job)
                        .await?;
                    return Ok(value);
                }
                Some(Reservation::Producer(lease)) => {
                    catalog
                        .analysis_use(scope, &key, &input.owner, &input.job)
                        .await?;
                    Some(lease)
                }
                None => None,
            };
            let request = async {
                if authorize().await? != *subject {
                    return Err(invalid("公文計費身分已變更。"));
                }
                prepare(prompt, message, wire_schema.clone(), subject.clone())
            }
            .await;
            let request = match request {
                Ok(req) => req,
                Err(e) => {
                    if let Some(lease) = lease {
                        lease.not_started().await?;
                    }
                    return Err(e);
                }
            };
            let reply = request.await?;
            if reply["error"] == "http" && reply["status"] == 429 {
                if let Some(lease) = lease {
                    lease.not_started().await?;
                }
                return Err(invalid("公文模型服務暫時達流量限制。"));
            }
            let value = reply
                .get("value")
                .filter(|v| valid(v))
                .ok_or_else(|| invalid("公文模型未交付有效的完整判讀；未自動重送。"))?
                .clone();
            if authorize().await? != *subject {
                return Err(invalid("公文授權已變更。"));
            }
            if let Some(lease) = lease {
                lease.publish(value.clone()).await?;
            }
            Ok(value)
        }
    };
    let mut message = json!({"sources":views});
    if chars > settings.read.max_source_chars
        || message.to_string().chars().count() > settings.read.max_source_chars * 2 + 4096
    {
        if !settings.read.large_sources {
            return Err(invalid("整組原文超過雲端輸入上限，未截斷送出。"));
        }
        message = long_source::project(&sources, settings, |msg, ids| {
            analyse(long_source::PROMPT.into(), msg, Some(ids))
        })
        .await?;
    }
    message.sort_all_objects();
    let message = message.to_string();
    let sources: Vec<Source> = sources
        .into_iter()
        .map(|s| Source {
            source_id: s.id,
            lines: s.lines,
            structural_lines: s.structural_lines.into_iter().collect(),
        })
        .collect();
    let ids: HashSet<_> = sources.iter().map(|s| s.source_id.clone()).collect();
    let ground = |analysis: &Value| -> Result<(String, Value)> {
        let (primary, document) = source_groups::analysis_document(analysis, &ids, metadata_text)?;
        let origin = sources
            .iter()
            .find(|s| s.source_id == primary)
            .ok_or_else(|| invalid("公文來源無效。"))?;
        let document = grounding::verify(&grounding::Request {
            document,
            source: metadata_text(&origin.lines.join("\n"))?,
            model: model.to_owned(),
            extraction_source: Some("EIP 同一簽核附件組判讀".into()),
            validate_calendar_description: false,
        })?;
        Ok((primary, document))
    };
    let mut analysis = analyse(prompt.clone(), message.clone(), None).await?;
    let mut grounded = ground(&analysis);
    let mut warnings = vec![];
    // A returned, schema-valid answer may need one content correction; a failed exchange is terminal.
    let check_completeness =
        settings.personal_group.is_some() || settings.automatic_tracking.is_some();
    let missing = if check_completeness
        && analysis["events"]
            .as_array()
            .is_some_and(|v| v.len() as u64 <= settings.events)
    {
        crate::source_clocks::uncovered(&analysis["events"], &sources)?
    } else {
        vec![]
    };
    if check_completeness
        && (!missing.is_empty()
            || grounded.is_err()
            || analysis["events"].as_array().is_some_and(Vec::is_empty))
    {
        let mut data: Value = serde_json::from_str(&message)?;
        let issue = if grounded.is_err() {
            "主公文或逐字證據待核對"
        } else {
            "請核對來源是否有未列入的期限。"
        };
        data["correction"] = json!({
            "uncovered_time_candidates": missing,
            "previous_events": analysis["events"],
            "previous_document": analysis["document"],
            "errors": [issue],
        });
        let message = data.to_string();
        if message.chars().count() <= settings.read.max_source_chars * 2 + 4096 {
            let undated = if settings.automatic_tracking == Some(true) {
                "仍須依追蹤提醒規則核對無明確期限的交辦工作。"
            } else {
                "未載明期限的交辦工作仍須列為 needs_review。"
            };
            let correction = format!(
                "{prompt}\n請根據全部原文核對上述問題，只更正有原文支持的欄位。{undated}若確實沒有待辦或工程活動，可保留空陣列。"
            );
            match analyse(correction, message, None).await {
                Ok(corrected) => {
                    analysis = corrected;
                    grounded = ground(&analysis);
                }
                Err(_) => {
                    warnings.push("內容複核未完成；請核對附件，尚無已驗證行程。".into());
                    analysis["events"] = Value::Null;
                }
            }
        } else if settings.automatic_tracking.is_some() {
            warnings.push("更正所需原文超過本次上限，請分批確認。".into());
            analysis["events"] = Value::Null;
        }
    }
    if authorize().await? != subject {
        return Err(invalid("公文計費身分已變更。"));
    }
    let (primary, document) = match grounded {
        Ok(value) => value,
        Err(_) if settings.personal_group.is_some() => {
            warnings.push("主公文欄位未通過來源核對，附件以待確認檔名交付。".into());
            (String::new(), Value::Null)
        }
        Err(e) => return Err(e),
    };
    if analysis["events"]
        .as_array()
        .is_some_and(|v| v.len() as u64 > settings.events)
        && check_completeness
    {
        warnings.push("行程數量超過本次判讀上限，請分批確認。".into());
        analysis["events"] = Value::Null;
    }
    let mut outputs = Vec::new();
    for (i, (file, (pdf, kind, reading_hash))) in input.files.iter().zip(&files).enumerate() {
        let suffix = if file.source_id == primary {
            String::new()
        } else {
            format!("_檔案{:02}", i + 1)
        };
        let stem = if document.is_null() {
            format!(
                "待確認_公文組{:02}_檔案{:02}",
                settings.personal_group.unwrap_or(1),
                i + 1
            )
        } else {
            stem(&document, &suffix)
        };
        let output = |ext: &str, kind, mime, bytes| Output {
            source_id: file.source_id.clone(),
            source_name: file.name.clone(),
            kind,
            mime,
            pdf_reading_sha256: None,
            bytes,
            name: format!("{stem}.{ext}"),
        };
        if settings.pdf {
            let bytes = tokio::fs::read(&pdf.path).await?;
            let sha = format!("{:x}", Sha256::digest(&bytes));
            if reading_hash.as_ref() != Some(&sha) {
                return Err(invalid("公文輸出與實際辨識的 PDF 版本不同。"));
            }
            let mut file = output("pdf", "document_pdf", "application/pdf", bytes);
            file.pdf_reading_sha256 = Some(sha);
            outputs.push(file);
        }
        if settings.word {
            match word::render(&pdf.path, &settings.read, *kind != "native_pdf_text").await {
                Ok(bytes) => outputs.push(output(
                    "docx",
                    "document_docx",
                    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                    bytes,
                )),
                Err(_) if settings.personal_group.is_some() => {
                    warnings.push(format!("附件 S{} 的 Word 轉檔未完成。", i + 1))
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(Report {
        warnings,
        document,
        analysis,
        sources,
        outputs,
    })
}
