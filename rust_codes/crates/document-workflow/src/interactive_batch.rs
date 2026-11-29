//! Group uploaded letters using verified physical pages, retaining original line coordinates for calendar review.
use crate::{
    Result,
    analysis_registry::{Reservation, cache_key},
    catalog::OutputCatalog,
    grounding,
    group_analysis::{self, Input, Output, Report, Settings},
    invalid, long_source, model_transport, ocr, office,
    semantic_review::Source,
    source_groups::{self, Sources, Span},
    word,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    future::Future,
    path::{Path, PathBuf},
    sync::LazyLock,
};

/// Batch warnings describe original attachments that could not be assigned to a verified letter.
pub struct Batch {
    pub groups: Vec<Letter>,
    pub warnings: Vec<String>,
}
pub struct Letter {
    pub report: Report,
    pub output_parts: HashMap<String, String>,
    pub related_letters: Vec<Value>,
    pub shared_outputs: Vec<(usize, String, String)>,
    pub complete_context: bool,
    pub source_ids: Vec<String>,
    pub reference: String,
}
struct PaidRead<'a, F> {
    subject: &'a str,
    scope: &'a str,
    input: &'a Input,
    catalog: &'a OutputCatalog,
    authorize: &'a F,
}
impl<F> PaidRead<'_, F> {
    async fn reply<A>(
        &self,
        stage: &str,
        request: model_transport::Request,
        mut parts: Vec<Value>,
        validate: impl Fn(&Value) -> Result<()>,
    ) -> Result<Value>
    where
        F: Fn() -> A,
        A: Future<Output = Result<String>>,
    {
        if (self.authorize)().await? != self.subject {
            return Err(invalid("公文計費身分已變更。"));
        }
        parts.extend([json!(request.base), request.body.clone()]);
        let key = cache_key(self.scope, stage, parts);
        let reservation = self.catalog.reserve_analysis(self.scope, &key).await?;
        self.catalog
            .analysis_use(self.scope, &key, &self.input.owner, &self.input.job)
            .await?;
        let reply = match reservation {
            Reservation::Ready(v) => v,
            Reservation::Producer(lease) => {
                if (self.authorize)().await.as_ref().ok().map(String::as_str) != Some(self.subject)
                {
                    lease.not_started().await?;
                    return Err(invalid("公文授權已變更。"));
                }
                let response = request.execute().await;
                if response["error"] == "http" && response["status"] == 429 {
                    lease.not_started().await?;
                    return Err(invalid("公文模型服務暫時達流量限制。"));
                }
                let value = response
                    .get("value")
                    .ok_or_else(|| invalid("模型未交付可核對的結果，未自動重送。"))?;
                validate(value)?;
                if (self.authorize)().await? != self.subject {
                    return Err(invalid("公文授權已變更。"));
                }
                lease.publish(value.clone()).await?;
                value.clone()
            }
        };
        validate(&reply)?;
        if (self.authorize)().await? != self.subject {
            return Err(invalid("公文授權已變更。"));
        }
        Ok(reply)
    }
}
static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("upload_analysis_schema.json")).expect("upload schema")
});
static WIRE_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    let mut schema = SCHEMA.clone();
    for name in ["CalendarEvent", "DocumentEvidence", "GroupDocument"] {
        schema["$defs"][name] = group_analysis::CONTRACT["wire_schema"]["$defs"][name].clone();
    }
    schema
});
static VALID: LazyLock<jsonschema::Validator> =
    LazyLock::new(|| jsonschema::draft202012::new(&SCHEMA).expect("upload schema validator"));
struct Physical {
    pdf: office::NormalizedPdf,
    pages: usize,
    layout: bool,
    name: String,
}
async fn compose(ids: &[String], files: &HashMap<String, Physical>, dir: &Path) -> Result<PathBuf> {
    let mut pages = Vec::new();
    for pid in ids {
        let (sid, n) = pid
            .split_once(":P")
            .ok_or_else(|| invalid("附件頁面無效。"))?;
        let n: usize = n.parse()?;
        let file = files.get(sid).ok_or_else(|| invalid("附件來源無效。"))?;
        if n == 0 || n > file.pages {
            return Err(invalid("附件頁碼超出來源範圍。"));
        }
        pages.push((sid, n));
    }
    let &(sid, _) = pages.first().ok_or_else(|| invalid("缺少附件頁面。"))?;
    if pages.len() == files[sid].pages && pages.iter().enumerate().all(|(i, x)| *x == (sid, i + 1))
    {
        return Ok(files[sid].pdf.path.clone());
    }
    let mut parts = Vec::new();
    for (index, (sid, n)) in pages.iter().enumerate() {
        let sub = dir.join(index.to_string());
        tokio::fs::create_dir(&sub).await?;
        parts.push(ocr::chunk_file(&files[*sid].pdf.path, &sub, *n, *n).await?);
    }
    if parts.len() == 1 {
        return Ok(parts.remove(0));
    }
    let dest = dir.join("document.pdf");
    parts.push(dest.clone());
    ocr::poppler(
        "pdfunite",
        &parts.iter().map(|p| p.as_os_str()).collect::<Vec<_>>(),
        30,
    )
    .await?;
    Ok(dest)
}

fn selected_sources(sources: &Sources, segments: &[(String, Vec<Span>)]) -> Vec<Source> {
    segments
        .iter()
        .map(|(id, spans)| {
            let source = &sources.by_id[id];
            let in_scope = |n| spans.iter().any(|s| s.start_line <= n && n <= s.end_line);
            Source {
                source_id: id.clone(),
                lines: source
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(i, l)| {
                        if in_scope(i + 1) {
                            l.clone()
                        } else {
                            String::new()
                        }
                    })
                    .collect(),
                structural_lines: source
                    .structural_lines
                    .iter()
                    .copied()
                    .filter(|n| in_scope(*n))
                    .collect(),
            }
        })
        .collect()
}
pub async fn run<F, A, P, B>(
    input: &Input,
    settings: &Settings,
    _valves: &Value,
    catalog: &OutputCatalog,
    authorize: F,
    progress: P,
) -> Result<Batch>
where
    F: Fn() -> A,
    A: Future<Output = Result<String>>,
    P: Fn(String) -> B,
    B: Future<Output = Result<()>>,
{
    if input.files.is_empty() || input.files.len() > settings.count {
        return Err(invalid("一次上傳文件數超過上限。"));
    }
    let subject = authorize().await?;
    let mut sources = Vec::new();
    let mut physical = HashMap::new();
    let mut views = Vec::new();
    let mut revisions = Vec::new();
    let (mut total, mut all_pages, mut pages, mut chars) = (0u64, 0usize, 0usize, 0usize);
    let mut unread = BTreeMap::new();
    let mut reader = settings.read.clone();
    // The batch enforces byte and page limits separately. The cloud text limit applies to each evidence window.
    reader.large_sources = true;
    for (idx, file) in input.files.iter().enumerate() {
        progress(format!(
            "正在讀取附件 {}/{}，辨識公文原文",
            idx + 1,
            input.files.len()
        ))
        .await?;
        if file.source_id != format!("S{}", idx + 1) {
            return Err(invalid("來源識別無效。"));
        }
        let bytes = tokio::fs::metadata(&file.path).await?.len();
        total = total
            .checked_add(bytes)
            .ok_or_else(|| invalid("附件大小無效。"))?;
        if total > settings.total_bytes {
            return Err(invalid("整批公文大小超過處理上限。"));
        }
        revisions.push(format!(
            "{:x}",
            Sha256::digest(tokio::fs::read(&file.path).await?)
        ));
        let mut source = source_groups::Source {
            id: file.source_id.clone(),
            lines: vec![],
            structural_lines: HashSet::new(),
        };
        let mut read = None;
        if let Ok(pdf) = office::normalize_for_read(
            &file.path,
            Some(settings.read.max_pdf_size_mb as u64 * 1024 * 1024),
        )
        .await
        {
            total = total
                .checked_add(
                    tokio::fs::metadata(&pdf.path)
                        .await?
                        .len()
                        .saturating_sub(bytes),
                )
                .ok_or_else(|| invalid("附件大小無效。"))?;
            if total > settings.total_bytes {
                return Err(invalid("整批公文大小超過處理上限。"));
            }
            if let Ok(Some(n)) = ocr::pdf_page_count(&pdf.path).await {
                all_pages = all_pages
                    .checked_add(n)
                    .ok_or_else(|| invalid("附件頁數無效。"))?;
                if all_pages > settings.total_pages {
                    return Err(invalid("整批公文頁數超過處理上限。"));
                }
                if (1..=settings.read.max_pdf_pages).contains(&n) {
                    read = ocr::read_document(&pdf.path, &reader).await.ok();
                    if let Some(ref item) = read {
                        source.lines = item.text.lines().map(str::to_owned).collect();
                        source.structural_lines = item.structural_lines.iter().copied().collect();
                        // A source must account for every physical page before the grouping model sees it.
                        let mut verified = Sources::new(vec![source]);
                        source = verified
                            .by_id
                            .remove(&file.source_id)
                            .expect("source inserted");
                        if verified.pages.len() != n
                            || !(1..=n).all(|i| {
                                verified
                                    .pages
                                    .contains_key(&format!("{}:P{i}", file.source_id))
                            })
                            || !long_source::mandatory_fit(&source, settings.read.max_source_chars)
                        {
                            source.lines.clear();
                            source.structural_lines.clear();
                            read = None;
                        }
                    }
                    if let Some(ref item) = read {
                        chars += item.text.chars().count();
                        pages += n;
                    }
                    let layout = read.as_ref().is_none_or(|r| r.kind != "native_pdf_text");
                    physical.insert(
                        file.source_id.clone(),
                        Physical {
                            pdf,
                            pages: n,
                            layout,
                            name: file.name.clone(),
                        },
                    );
                }
            }
        }
        if read.is_none() {
            unread.insert(file.source_id.clone(), "無法完整讀取文字或核對實體頁面。");
        }
        views.push(json!({"source_id":file.source_id,"name":format!("{}.pdf",file.source_id),"lines":source.lines.iter().enumerate().filter(|(_,l)|!l.trim().is_empty()).map(|(i,l)|json!([i+1,l])).collect::<Vec<_>>()}));
        sources.push(source);
    }
    if unread.len() == input.files.len() {
        return Ok(Batch {
            groups: vec![],
            warnings: input
                .files
                .iter()
                .map(|f| format!("{}（{}）未能讀取，已保留原始附件。", f.name, f.source_id))
                .collect(),
        });
    }
    let scope = format!("http://eip.jiedar.com.tw:{}", catalog.schema);
    let paid = PaidRead {
        subject: &subject,
        scope: &scope,
        input,
        catalog,
        authorize: &authorize,
    };
    let mut data = json!({"sources":views});
    if chars > settings.read.max_source_chars
        || data.to_string().chars().count() > settings.read.max_source_chars * 2 + 4096
    {
        let paid = &paid;
        data = long_source::project(&sources,settings,|message,ids|async move{
            let spec=serde_json::from_value(json!({"purpose":"analysis","model":settings.model,"developer":long_source::PROMPT,"message":message,"source":"paddle_layout_ocr","schema":*long_source::SCHEMA,"tokens":settings.tokens,"explicit_tokens":true,"timeout":settings.timeout,"effort":settings.effort}))?;
            let req=model_transport::Request::prepare(spec,Some(paid.subject)).map_err(invalid)?;
            paid.reply("upload-source-evidence",req,vec![],|v|long_source::acknowledge(v,&ids).map(|_|())).await
        }).await?;
    }
    let sources = Sources::new(sources);
    let ordered_pages: BTreeMap<_, _> = sources.pages.iter().collect();
    data["pages"] = json!(ordered_pages);
    let unread_ids: HashSet<_> = unread.keys().cloned().collect();
    data["unread_sources"] = if unread.is_empty() {
        json!([])
    } else {
        json!(unread)
    };
    let prompt = format!(
        "{}\n{}",
        include_str!("upload_analysis_prompt.txt"),
        group_analysis::CONTRACT["prompt"]
            .as_str()
            .unwrap()
            .replace("{{max_events}}", &settings.events.to_string())
    );
    for attempt in 0..2 {
        progress(
            if attempt == 0 {
                "正在判讀公文內容、分組並核對附件關聯"
            } else {
                "正在依原文重新核對公文分組"
            }
            .into(),
        )
        .await?;
        data.sort_all_objects();
        let spec = serde_json::from_value(
            json!({"purpose":"analysis","model":settings.model,"developer":prompt,"message":data.to_string(),"source":"paddle_layout_ocr","schema":*WIRE_SCHEMA,"tokens":(settings.tokens*pages as u64+3000).min(30000),"explicit_tokens":true,"timeout":settings.timeout,"effort":settings.effort}),
        )?;
        if authorize().await? != subject {
            return Err(invalid("公文計費身分已變更。"));
        }
        let request = model_transport::Request::prepare(spec, Some(&subject)).map_err(invalid)?;
        let reply = paid
            .reply("upload-grouping", request, vec![json!(revisions)], |v| {
                if VALID.is_valid(v) {
                    Ok(())
                } else {
                    Err(invalid("模型未交付有效的完整分組，未自動重送。"))
                }
            })
            .await?;
        let verified = source_groups::verify(
            serde_json::from_value(reply["grouping"].clone())?,
            &sources,
            &unread_ids,
            group_analysis::metadata_text,
        );
        let groups = match verified {
            Ok(group) => group,
            Err(err) if attempt == 0 => {
                data["correction"] =
                    json!({"errors":[err.to_string()],"previous_grouping":reply["grouping"]});
                continue;
            }
            Err(err) => return Err(err),
        };
        if authorize().await? != subject {
            return Err(invalid("公文授權已變更。"));
        }
        let mut answers = HashMap::new();
        for answer in reply["analysis"]["groups"]
            .as_array()
            .ok_or_else(|| invalid("公文分析格式無效。"))?
        {
            let reference = answer["reference_number"].as_str().unwrap_or_default();
            answers
                .entry(reference)
                .and_modify(|v| *v = None)
                .or_insert(Some(&answer["analysis"]));
        }
        let mut reports = Vec::new();
        let mut emitted: HashMap<Vec<String>, (usize, Vec<String>)> = HashMap::new();
        for (g, context) in groups.grouping.groups.iter().zip(&groups.contexts) {
            let answer = answers
                .get(g.reference_number.as_str())
                .copied()
                .flatten()
                .unwrap_or(&Value::Null);
            let origin = selected_sources(
                &sources,
                &[(
                    context.focus.primary_source_id.clone(),
                    context.focus.main_spans.clone(),
                )],
            );
            let selected = selected_sources(&sources, &context.selected);
            let ground = (|| {
                let ids = selected.iter().map(|s| s.source_id.clone()).collect();
                let (primary, doc) =
                    source_groups::analysis_document(answer, &ids, group_analysis::metadata_text)?;
                if primary != context.focus.primary_source_id {
                    return Err(invalid("主公文來源不符。"));
                }
                let doc = grounding::verify(&grounding::Request {
                    document: doc,
                    source: group_analysis::metadata_text(&origin[0].lines.join("\n"))?,
                    model: settings.model.clone(),
                    extraction_source: Some("上傳公文分組判讀".into()),
                    validate_calendar_description: false,
                })?;
                if grounding::normalized(doc["reference_number"].as_str().unwrap_or_default())
                    != grounding::normalized(&g.reference_number)
                {
                    return Err(invalid("文號與本組原文不符。"));
                }
                Ok(doc)
            })();
            let (document, mut warnings) = match ground {
                Ok(doc) => (doc, Vec::new()),
                Err(_) => (
                    Value::Null,
                    vec!["公文字段未通過來源核對，請確認原始頁面。".into()],
                ),
            };
            let refs: HashSet<&str> = g
                .related_reference_numbers
                .iter()
                .map(String::as_str)
                .chain(
                    g.attachments
                        .iter()
                        .map(|a| a.reference_number.as_str())
                        .filter(|s| !s.is_empty()),
                )
                .collect();
            let missing: std::collections::BTreeSet<&str> = groups
                .grouping
                .groups
                .iter()
                .filter(|other| {
                    other.reference_number == g.reference_number
                        || refs.contains(other.reference_number.as_str())
                })
                .flat_map(|other| other.unread_source_ids.iter().map(String::as_str))
                .collect();
            let mut provenance = selected
                .iter()
                .map(|s| s.source_id.clone())
                .collect::<Vec<_>>();
            for sid in &missing {
                if let Some(f) = input.files.iter().find(|f| f.source_id == *sid) {
                    warnings.push(format!(
                        "{}（{}）未完整讀取，本組未產生日曆行程。",
                        f.name, sid
                    ));
                }
                if !provenance.iter().any(|s| s == sid) {
                    provenance.push((*sid).to_owned());
                }
            }
            progress(format!(
                "正在產生第 {} 組公文的 PDF 與可編輯 Word",
                reports.len() + 1
            ))
            .await?;
            let mut outputs = Vec::new();
            let mut output_parts = HashMap::new();
            let mut shared_outputs = Vec::new();
            let main = if document.is_null() {
                format!(
                    "{}_日期主旨待確認",
                    group_analysis::clean_name(&g.reference_number)
                )
            } else {
                group_analysis::stem(&document, "")
            };
            for (idx, ids) in std::iter::once(&g.main_pages)
                .chain(
                    g.attachments
                        .iter()
                        .filter(|a| !a.page_ids.is_empty())
                        .map(|a| &a.page_ids),
                )
                .enumerate()
            {
                let part = if idx == 0 {
                    "主文".to_owned()
                } else {
                    g.attachments
                        .iter()
                        .find(|a| &a.page_ids == ids)
                        .map(|a| a.original_label.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| format!("附件 {idx}"))
                };
                if let Some((prior, names)) = emitted.get(ids) {
                    for name in names {
                        shared_outputs.push((*prior, name.clone(), part.clone()));
                    }

                    continue;
                }
                let sid = &sources.pages[&ids[0]].source_id;
                let name = if idx == 0 {
                    main.clone()
                } else {
                    let title = groups
                        .grouping
                        .attachment_names
                        .iter()
                        .find(|n| n.page_ids.iter().collect::<HashSet<_>>() == ids.iter().collect())
                        .map(|n| group_analysis::clean_name(&n.title))
                        .unwrap_or_else(|| "附件".into());
                    format!(
                        "{}_附件{:02}_{}",
                        group_analysis::truncate(&main, 100),
                        idx,
                        group_analysis::truncate(&title, 90)
                    )
                };
                let dir = tempfile::tempdir()?;
                let path = match compose(ids, &physical, dir.path()).await {
                    Ok(path) => path,
                    Err(_) => {
                        warnings.push(format!(
                            "{} 的 {} 頁面無法完整輸出。",
                            g.reference_number,
                            ids.join("、")
                        ));
                        continue;
                    }
                };
                for ext in ["pdf", "docx"] {
                    output_parts.insert(format!("{name}.{ext}"), part.clone());
                }
                let output = |ext: &str, kind, mime, bytes| Output {
                    source_id: sid.clone(),
                    source_name: physical[sid].name.clone(),
                    pdf_reading_sha256: None,
                    name: format!("{name}.{ext}"),
                    kind,
                    mime,
                    bytes,
                };
                let start = outputs.len();
                if settings.pdf {
                    match tokio::fs::read(&path).await {
                        Ok(bytes) => {
                            outputs.push(output("pdf", "document_pdf", "application/pdf", bytes))
                        }
                        Err(_) => warnings.push(format!(
                            "{} 的 {} 頁面未能儲存。",
                            g.reference_number,
                            ids.join("、")
                        )),
                    }
                }
                if settings.word {
                    let layout = ids
                        .iter()
                        .any(|pid| physical[&sources.pages[pid].source_id].layout);
                    match word::render(&path,&reader,layout).await{
                        Ok(bytes)=>outputs.push(output("docx","document_docx","application/vnd.openxmlformats-officedocument.wordprocessingml.document",bytes)),
                        Err(_)=>warnings.push(format!("{} 的 {} 頁面未能轉成 Word。",g.reference_number,ids.join("、"))),
                    }
                }
                emitted.insert(
                    ids.clone(),
                    (
                        reports.len(),
                        outputs[start..].iter().map(|o| o.name.clone()).collect(),
                    ),
                );
            }
            reports.push(Letter {
                shared_outputs,
                output_parts,
                related_letters: g.attachments.iter().filter(|a|!a.reference_number.is_empty()).map(|a|
                    json!({"reference_number":a.reference_number,"label":if a.original_label.is_empty() {"附件"} else {&a.original_label}})
                ).collect(),
                complete_context: missing.is_empty() && !document.is_null(),
                source_ids: provenance,
                reference: g.reference_number.clone(),
                report: Report {
                    warnings,
                    document,
                    analysis: answer.clone(),
                    sources: selected,
                    outputs,
                },
            });
        }
        let warnings = groups
            .grouping
            .unassigned_source_ids
            .iter()
            .filter_map(|id| {
                input.files.iter().find(|f| f.source_id == *id).map(|f| {
                    format!(
                        "{}（{}）{}，未歸入已核對的公文。",
                        f.name,
                        id,
                        if unread.contains_key(id) {
                            "未能讀取"
                        } else {
                            "歸屬待確認"
                        }
                    )
                })
            })
            .collect();
        return Ok(Batch {
            groups: reports,
            warnings,
        });
    }
    Err(invalid("公文分組無法核對。"))
}
