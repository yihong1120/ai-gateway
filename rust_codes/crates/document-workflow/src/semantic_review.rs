//! Independent document-calendar reviewer. A model decision is accepted only after
//! checking each citation against the original authorized attachment and its date.
use crate::{Result, dates, invalid, model_transport, source_dates};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    sync::LazyLock,
};

const BAD: &str = "行事曆語意核對回應格式無效，未自動匯入。";
static CONTRACT: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("semantic_review_contract.json"))
        .expect("bundled calendar review contract")
});
static WRAPPER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:(?<math>\$\$?)[ \t]*)?\\(?:underline|text|textbf|textit|textrm|textnormal|emph)[ \t]*\{").unwrap()
});
static DELIM: LazyLock<fancy_regex::Regex> =
    LazyLock::new(|| fancy_regex::Regex::new(r"(?<!\\)(?:\$\$|\$)").unwrap());

pub(crate) fn clean(text: &str, depth: usize) -> Result<String> {
    if depth > 24 {
        return Err(invalid("OCR 排版巢狀過深，請核對；未截斷文字。"));
    }
    let mut out = String::new();
    let mut cursor = 0;
    let mut dollars = DELIM
        .find_iter(text)
        .collect::<std::result::Result<Vec<_>, _>>()?
        .into_iter()
        .peekable();
    let mut mode = None;
    while let Some(cap) = WRAPPER.captures_at(text, cursor) {
        let m = cap.get(0).unwrap();
        while dollars.peek().is_some_and(|d| d.start() < m.start()) {
            let d = dollars.next().unwrap().as_str();
            mode = match mode {
                None => Some(d),
                Some(prev) if prev == d => None,
                other => other,
            };
        }
        let mut nesting = 1;
        let mut pos = m.end();
        let b = text.as_bytes();
        while pos < b.len() && nesting > 0 {
            match b[pos] {
                b'\\' if matches!(b.get(pos + 1), Some(b'{' | b'}')) => pos += 1,
                b'{' => nesting += 1,
                b'}' => nesting -= 1,
                _ => (),
            }
            pos += 1;
        }
        if nesting != 0 {
            break;
        }
        let mut end = pos;
        if let Some(marker) = cap.name("math") {
            let tail = text[pos..].trim_start_matches([' ', '\t']);
            if !tail.starts_with(marker.as_str()) {
                out.push_str(&text[cursor..pos]);
                cursor = pos;
                continue;
            }
            end = text.len() - tail.len() + marker.len();
            while dollars.peek().is_some_and(|m| m.start() < end) {
                dollars.next();
            }
        } else if mode.is_some() {
            out.push_str(&text[cursor..pos]);
            cursor = pos;
            continue;
        }
        out.push_str(&text[cursor..m.start()]);
        out.push_str(&clean(&text[m.end()..pos - 1], depth + 1)?);
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    Ok(out)
}

#[derive(Deserialize, Serialize)]
pub struct Source {
    pub source_id: String,
    pub lines: Vec<String>,
    #[serde(default)]
    pub structural_lines: BTreeSet<usize>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Span {
    pub source_id: String,
    pub start_line: usize,
    pub end_line: usize,
}
#[derive(Deserialize, Serialize)]
pub struct Candidate {
    pub event: Map<String, Value>,
    /// These audited proof objects come from the calculator, never from model output.
    #[serde(default)]
    pub relative: Option<Value>,
    #[serde(default)]
    pub tracking: Option<Value>,
    #[serde(default)]
    pub action_evidence: String,
}
#[derive(Deserialize, Serialize)]
pub struct Input {
    #[serde(default)]
    pub sources: Vec<Source>,
    /// Optional prompt projection already selected by the complete long-source reader.
    #[serde(default)]
    pub model_sources: Option<Vec<Value>>,
    pub candidates: Vec<Candidate>,
    #[serde(default)]
    pub shared: bool,
}
#[derive(Serialize)]
pub struct Prepared {
    pub prompt: String,
    pub message: Value,
}
fn field<'a>(value: &'a Value, k: &str) -> &'a str {
    value[k].as_str().unwrap_or_default()
}
impl Input {
    fn current(&self) -> Vec<&Candidate> {
        self.candidates
            .iter()
            .filter(|c| c.event.get("status") == Some(&json!("current")))
            .collect()
    }
    fn valid_sources(&self) -> Result<()> {
        let mut ids = HashSet::new();
        if self
            .sources
            .iter()
            .any(|s| s.source_id.is_empty() || !ids.insert(&s.source_id))
        {
            return Err(invalid("行程引用未授權或不存在的附件來源。"));
        }
        Ok(())
    }
    pub fn prepare(&self) -> Result<Prepared> {
        self.valid_sources()?;
        let model_sources=self.model_sources.clone().unwrap_or_else(||self.sources.iter().map(|s|{
            let lines=s.lines.iter().enumerate().filter_map(|(i,line)|{
                let text=line.trim_matches(dates::space);
                (!text.is_empty() && !(s.structural_lines.contains(&(i+1)) && matches!(text,"<ocr-block>"|"</ocr-block>"))).then_some(json!([i+1,line]))
            }).collect::<Vec<_>>();
            json!({"source_id":s.source_id,"name":format!("{}.pdf",s.source_id),"lines":lines})
        }).collect());
        let mut events = Vec::new();
        let mut relative = vec![];
        let mut tracking = vec![];
        for (index, c) in self.current().iter().enumerate() {
            let mut event: Value = Value::Object(
                c.event
                    .iter()
                    .filter(|(k, _)| !k.starts_with('_'))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            );
            if self.shared && (c.relative.is_some() || c.tracking.is_some()) {
                event["start_date"] = Value::Null;
                event["end_date"] = Value::Null;
                event["tentative_schedule"] = Value::Null;
                if !event["assignment"].is_null() && !event["assignment"].is_object() {
                    return Err(invalid("行程責任與日期資料格式無效。"));
                }
                event["assignment"]["anchor_date"] = Value::Null;
            }
            events.push(event);
            for (proof, list) in [(&c.relative, &mut relative), (&c.tracking, &mut tracking)] {
                if let Some(proof) = proof {
                    let mut info = proof.as_object().ok_or_else(|| invalid(BAD))?.clone();
                    if self.shared {
                        for key in [
                            "anchor_date",
                            "anchor_source",
                            "deadline",
                            "reminder_date",
                            "receipt_date_recorded",
                        ] {
                            info.remove(key);
                        }
                    }
                    info.insert("index".into(), json!(index));
                    list.push(info);
                }
            }
        }
        let mut prompt = field(&CONTRACT, "prompt").to_string();
        let mut message = json!({"sources":model_sources,"events":events});
        if !relative.is_empty() {
            message["date_calculations"] = json!(relative);
            prompt += field(&CONTRACT, "relative");
        }
        if !tracking.is_empty() {
            message["tracking_reminders"] = json!(tracking);
            prompt += field(&CONTRACT, "tracking");
        }
        if self.shared {
            prompt += field(&CONTRACT, "shared");
        }
        Ok(Prepared { prompt, message })
    }
    fn resolve(&self, spans: &[Span]) -> Result<Vec<(&Source, usize, usize, String)>> {
        if spans.iter().any(|span| {
            !self
                .sources
                .iter()
                .any(|src| src.source_id == span.source_id)
        }) {
            return Err(invalid("行程引用未授權或不存在的附件來源。"));
        }
        let mut result = Vec::new();
        for source in &self.sources {
            let mut ranges: Vec<_> = spans
                .iter()
                .filter(|s| s.source_id == source.source_id)
                .map(|s| (s.start_line, s.end_line))
                .collect();
            if ranges.is_empty() {
                continue;
            }
            let size = source.lines.len();
            if source.structural_lines.iter().any(|i| *i == 0 || *i > size) {
                return Err(invalid("行程版面標記來源紀錄無效。"));
            }
            ranges.sort_unstable();
            let mut merged: Vec<(usize, usize)> = vec![];
            for (first, last) in ranges {
                if first == 0 || first > last || last > size + 1 {
                    return Err(invalid("行程來源行號越界、重疊或順序不符。"));
                }
                let last = last.min(size);
                if let Some(prev) = merged.last_mut()
                    && first <= prev.1 + 1
                {
                    prev.1 = prev.1.max(last)
                } else {
                    merged.push((first, last));
                }
            }
            for (first, last) in merged {
                let mut lines = vec![];
                for i in first..=last {
                    if source.structural_lines.contains(&i) {
                        continue;
                    }
                    let line = &source.lines[i - 1];
                    if ["<page", "</page", "<ocr-block", "</ocr-block"]
                        .iter()
                        .any(|tag| line.trim_matches(dates::space).starts_with(tag))
                    {
                        return Err(invalid("行程原文包含來源未確認的版面標記，請檢查。"));
                    }
                    lines.push(line.as_str());
                }
                let quote = lines.join("\n");
                let quote = quote.trim_matches(dates::space);
                if quote.is_empty() {
                    return Err(invalid("行程來源只有空白或系統標記。"));
                }
                result.push((source, first, last, quote.to_owned()));
            }
        }
        Ok(result)
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Keep,
    Merge,
    Reject,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub index: usize,
    pub decision: Decision,
    pub target: Option<usize>,
    pub reason: String,
    pub evidence_spans: Vec<Span>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_fields: Option<Vec<String>>,
}
#[derive(Deserialize)]
pub struct Reply {
    pub issues: Vec<String>,
    pub checks: Vec<Check>,
}
#[derive(Serialize)]
pub struct Review {
    pub approved: bool,
    pub issues: Vec<String>,
    pub global_issues: Vec<String>,
    pub checks: Vec<Check>,
}
pub fn review(input: &Input, reply: Reply) -> Result<Review> {
    input.valid_sources()?;
    let events = input.current();
    let count = events.len();
    if reply.checks.len() != count
        || reply
            .issues
            .iter()
            .any(|x| x.trim_matches(dates::space).is_empty())
    {
        return Err(invalid(BAD));
    }
    let mut checks = reply.checks;
    checks.sort_by_key(|c| c.index);
    for (i, check) in checks.iter_mut().enumerate() {
        let blocking = check.blocking_fields.as_deref().unwrap_or_default();
        if check.index != i
            || check.reason.trim_matches(dates::space).is_empty()
            || !(1..=16).contains(&check.evidence_spans.len())
            || blocking.iter().any(|k| {
                !matches!(
                    k.as_str(),
                    "action"
                        | "start_date"
                        | "start_time"
                        | "end_date"
                        | "end_time"
                        | "event_relation"
                        | "effect"
                        | "duplicate"
                        | "responsible_party"
                        | "location"
                )
            })
        {
            return Err(invalid(BAD));
        }
        if check.decision == Decision::Reject
            && !blocking.is_empty()
            && blocking.iter().all(|k| {
                matches!(k.as_str(), "responsible_party" | "location")
                    && events[i].event.get(k).is_none_or(Value::is_null)
            })
        {
            check.decision = Decision::Keep;
            check.target = None;
        }
    }
    let mut grounded = Vec::with_capacity(count);
    for check in &checks {
        let parts = input.resolve(&check.evidence_spans)?;
        if check.decision == Decision::Merge {
            if !check.target.is_some_and(|t| {
                t < count && t != check.index && checks[t].decision == Decision::Keep
            }) {
                return Err(invalid("行事曆合併對應無效，未自動匯入。"));
            }
        } else if check.target.is_some() {
            return Err(invalid("非合併行程不得指定合併對象。"));
        }
        grounded.push(parts);
    }
    for (i, check) in checks.iter_mut().enumerate() {
        let candidate = events[i];
        let Some(start) = candidate
            .event
            .get("start_date")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if check.decision != Decision::Keep {
            continue;
        }
        let parts = &grounded[i];
        let quote = parts
            .iter()
            .map(|p| p.3.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let verified = if let Some(proof) = &candidate.relative {
            field(proof, "deadline") == start
                && dates::matches(&quote, &serde_json::from_value(proof.clone())?)
        } else if let Some(proof) = &candidate.tracking {
            let spans: Vec<Span> = serde_json::from_value(
                candidate
                    .event
                    .get("evidence_spans")
                    .and_then(|r| r.get("action"))
                    .cloned()
                    .unwrap_or(json!([])),
            )?;
            tracking_date(start, proof, &candidate.action_evidence, &quote)
                && parts.iter().any(|p| {
                    spans.iter().any(|s| {
                        s.source_id == p.0.source_id && s.end_line >= p.1 && s.start_line <= p.2
                    })
                })
        } else {
            let mut seen = HashSet::new();
            let sources = parts
                .iter()
                .filter(|p| seen.insert(p.0.source_id.as_str()))
                .map(|p| clean(&p.0.lines.join("\n"), 0))
                .collect::<Result<Vec<_>>>()?;
            let cleaned = clean(&quote, 0)?;
            source_dates::supports(
                start,
                cleaned.lines().map(str::to_owned).collect(),
                &sources,
            )?
        };
        if !verified {
            check.decision = Decision::Reject;
            check.reason = "核對者所引原文未支持本項排程日期。".to_owned();
        }
    }
    for i in 0..count {
        if checks[i].decision == Decision::Merge
            && checks[checks[i].target.unwrap()].decision != Decision::Keep
        {
            checks[i].decision = Decision::Reject;
            checks[i].target = None;
            checks[i].reason = "合併目標未通過排程日期來源核對。".into();
        }
    }
    let mut issues = reply.issues.clone();
    issues.extend(
        checks
            .iter()
            .filter(|c| c.decision == Decision::Reject)
            .map(|c| format!("行程 {}：{}", c.index + 1, c.reason)),
    );
    Ok(Review {
        approved: reply.issues.is_empty()
            && (checks.is_empty() || checks.iter().any(|c| c.decision == Decision::Keep)),
        issues,
        global_issues: reply.issues,
        checks,
    })
}
fn tracking_date(start: &str, proof: &Value, original: &str, evidence: &str) -> bool {
    let Some(offset) = proof["days_after_anchor"].as_u64() else {
        return false;
    };
    dates::tracking_supports(
        start,
        field(proof, "reminder_date"),
        field(proof, "anchor_date"),
        &offset.to_string(),
        original,
        evidence,
    )
}

#[derive(Deserialize)]
pub struct Attachment {
    pub source_id: String,
    pub path: std::path::PathBuf,
}

impl Input {
    /// The authenticated caller supplies only the system paths its owner can read.
    pub async fn read_attachments(
        &mut self,
        files: &[Attachment],
        options: &crate::ocr::ReadSettings,
    ) -> Result<()> {
        let mut ids: HashSet<_> = self.sources.iter().map(|s| s.source_id.clone()).collect();
        for f in files {
            if f.source_id.is_empty() || !ids.insert(f.source_id.clone()) {
                return Err(invalid("附件識別碼重複或空白。"));
            }
            let limit =
                (!options.large_sources).then_some(options.max_pdf_size_mb as u64 * 1024 * 1024);
            let normalized = crate::office::normalize_for_read(&f.path, limit).await?;
            let reading = crate::ocr::read_document(&normalized.path, options).await?;
            self.sources.push(Source {
                source_id: f.source_id.clone(),
                lines: reading.text.lines().map(str::to_owned).collect(),
                structural_lines: reading.structural_lines.into_iter().collect(),
            });
        }
        Ok(())
    }
    fn check_views(&self) -> Result<()> {
        let Some(views) = &self.model_sources else {
            return Ok(());
        };
        let bad = || invalid("模型核對來源與授權附件不符。");
        let mut seen = HashSet::new();
        for view in views {
            let sid = view["source_id"].as_str().ok_or_else(bad)?;
            let source = self
                .sources
                .iter()
                .find(|s| s.source_id == sid)
                .ok_or_else(bad)?;
            if !seen.insert(sid) {
                return Err(bad());
            }
            let lines: Vec<(usize, String)> =
                serde_json::from_value(view["lines"].clone()).map_err(|_| bad())?;
            let offsets: Option<Vec<(usize, usize, usize)>> = view
                .get("fragment_offsets")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| bad())?;
            if offsets.as_ref().is_some_and(|v| v.len() != lines.len()) {
                return Err(bad());
            }
            for (i, (number, text)) in lines.iter().enumerate() {
                let original = source
                    .lines
                    .get(number.checked_sub(1).ok_or_else(bad)?)
                    .ok_or_else(bad)?;
                let matches = if let Some(offsets) = &offsets {
                    let (n, start, end) = offsets[i];
                    n == *number
                        && start <= end
                        && end <= original.chars().count()
                        && original
                            .chars()
                            .skip(start)
                            .take(end - start)
                            .eq(text.chars())
                } else {
                    original == text
                };
                if !matches {
                    return Err(bad());
                }
            }
        }
        if seen.len() != self.sources.len() {
            return Err(bad());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
pub struct Model {
    pub model: String,
    pub effort: String,
    pub tokens: u64,
    pub timeout: u64,
}
pub async fn request(input: &Input, options: Model) -> Result<Review> {
    input.check_views()?;
    let mut prepared = input.prepare()?;
    if input.shared {
        for source in prepared.message["sources"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            if source.get("name").is_some()
                && let Some(id) = source["source_id"].as_str()
            {
                source["name"] = json!(format!("{id}.pdf"));
            }
        }
    }
    let spec = serde_json::from_value(
        json!({"purpose":"analysis","model":options.model,"developer":prepared.prompt,
        "message":prepared.message.to_string(),"source":"paddle_layout_ocr","schema":CONTRACT["schema"],"effort":options.effort,
        "tokens":options.tokens,"timeout":options.timeout}),
    )?;
    let req = model_transport::Request::prepare(spec, None).map_err(invalid)?;
    let reply = req.execute().await;
    let raw = reply
        .get("value")
        .ok_or_else(|| invalid("公文語意核對服務未交付完整結果。"))?;
    review(
        input,
        serde_json::from_value(raw.clone()).map_err(|_| invalid(BAD))?,
    )
}

fn spans(refs: &Value, k: &str) -> Result<Vec<Span>> {
    let value = refs
        .get(k)
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or(json!([]));
    serde_json::from_value(value).map_err(|_| invalid("行程欄位缺少有效的來源行號。"))
}
pub fn review_schema() -> Value {
    CONTRACT["schema"].clone()
}
impl Input {
    pub fn verifies_date(&self, day: &str, spans: &[Span]) -> Result<bool> {
        let parts = self.resolve(spans)?;
        let text = parts
            .iter()
            .map(|p| p.3.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let mut seen = HashSet::new();
        let sources = parts
            .iter()
            .filter(|p| seen.insert(&p.0.source_id))
            .map(|p| clean(&p.0.lines.join("\n"), 0))
            .collect::<Result<Vec<_>>>()?;
        source_dates::supports(
            day,
            clean(&text, 0)?.lines().map(str::to_owned).collect(),
            &sources,
        )
    }
    pub fn event_context(&self, event: &Value) -> Result<String> {
        let mut selected: Vec<Span> = serde_json::from_value(event["description_spans"].clone())?;
        for k in [
            "relevance",
            "title",
            "action",
            "start_date",
            "start_time",
            "end_date",
            "end_time",
            "project_name",
            "location",
            "responsible_party",
            "anchor_date",
        ] {
            selected.extend(spans(&event["evidence_spans"], k)?);
        }
        Ok(self
            .resolve(&selected)?
            .iter()
            .map(|(src, start, end, text)| format!("{} L{start}–{end}：{text}", src.source_id))
            .collect::<Vec<_>>()
            .join("\n"))
    }
    pub fn quote(&self, source: &[Span]) -> Result<String> {
        if !(1..=16).contains(&source.len()) {
            return Err(invalid("行程欄位缺少有效的來源行號。"));
        }
        Ok(self
            .resolve(source)?
            .into_iter()
            .map(|part| part.3)
            .collect::<Vec<_>>()
            .join("\n"))
    }
    fn unique_project(&self, raw: &str) -> Result<Option<Span>> {
        let target = dates::normalized(&clean(raw, 0)?);
        if target.is_empty() {
            return Ok(None);
        }
        let mut found = None;
        for source in &self.sources {
            let mut text = String::new();
            let mut offsets = vec![0];
            for line in &source.lines {
                text.push_str(&dates::normalized(&clean(line, 0)?));
                offsets.push(text.len());
            }
            let mut offset = 0;
            while let Some(at) = text[offset..].find(&target) {
                if found.is_some() {
                    return Ok(None);
                }
                let start = offset + at;
                let end = start + target.len() - 1;
                found = Some(Span {
                    source_id: source.source_id.clone(),
                    start_line: offsets.partition_point(|n| *n <= start),
                    end_line: offsets.partition_point(|n| *n <= end),
                });
                offset = start + text[start..].chars().next().unwrap().len_utf8();
            }
        }
        Ok(found)
    }
    /// Normalize an individual model candidate before independent semantic review.
    /// The addressee line alone cannot establish who performs the scheduled action.
    pub fn optional_fields(&self, mut event: Value) -> Result<Value> {
        if event["status"] != "current" || event["evidence_spans"].is_null() {
            return Ok(event);
        }
        let mut refs = event["evidence_spans"].clone();
        if refs["title"].is_null() || refs["title"] == json!([]) {
            refs["title"] = json!(spans(&refs, "action")?);
        }
        if event["start_date"] == event["end_date"] {
            let end = spans(&refs, "end_date")?;
            let quote = if end.is_empty() {
                String::new()
            } else {
                self.quote(&end)?
            };
            if !source_dates::has_literal_event_day(&clean(&quote, 0)?)? {
                let mut combined = vec![];
                let mut seen = HashSet::new();
                for r in spans(&refs, "start_date")?.into_iter().chain(end) {
                    if seen.insert((r.source_id.clone(), r.start_line, r.end_line)) {
                        combined.push(r);
                    }
                }
                refs["end_date"] = json!(combined);
            }
        }
        if let Some(project) = event["project_name"]
            .as_str()
            .filter(|s| !s.trim_matches(dates::space).is_empty())
            && let Some(place) = self.unique_project(project)?
        {
            refs["project_name"] = json!([place]);
        }
        let mut notices = vec![];
        for (field, label) in [("responsible_party", "負責人／單位"), ("location", "地點")]
        {
            let Some(name) = event[field]
                .as_str()
                .filter(|s| !s.is_empty() && *s != "未載明")
            else {
                continue;
            };
            let expected = dates::normalized(&clean(name, 0)?);
            let proof = dates::normalized(&clean(&self.quote(&spans(&refs, field)?)?, 0)?);
            let mut valid = name.chars().count() <= 300 && proof.contains(&expected);
            if field == "responsible_party" {
                let action = spans(&refs, "action")?;
                let action_quote = dates::normalized(&clean(&self.quote(&action)?, 0)?);
                valid &= action_quote.contains(&expected);
                if valid {
                    refs[field] = json!(action);
                }
            }
            if !valid {
                event[field] = Value::Null;
                refs[field] = json!([]);
                if field == "responsible_party" && !event["assignment"].is_null() {
                    event["assignment"]["executor"] = Value::Null;
                }
                notices.push(format!(
                    "{label}未能逐字核對，未自動填入；請依下方原文確認。"
                ));
            }
        }
        event["evidence_spans"] = refs;
        event["_field_notices"] = json!(notices);
        Ok(event)
    }
}
