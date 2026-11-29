//! Admit owned uploads and verify model-proposed groups against physical document pages.
use crate::{Result, grounding::normalized, invalid};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};

pub fn attachment_ids(ids: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    ids.into_iter()
        .filter(|id| {
            !id.is_empty()
                && !["http://", "https://", "data:"]
                    .iter()
                    .any(|p| id.starts_with(p))
                && seen.insert(id.clone())
        })
        .collect()
}

pub fn source_kind(suffix: &str, mime: &str) -> Option<&'static str> {
    match (suffix, mime) {
        (".doc" | ".docx" | ".odt", _)
        | (
            _,
            "application/msword"
            | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            | "application/vnd.oasis.opendocument.text",
        ) => Some("office"),
        (".pdf", _) | (_, "application/pdf") => Some("pdf"),
        (".jpg" | ".jpeg" | ".png" | ".webp" | ".heic" | ".heif", _)
        | (
            _,
            "image/jpeg"
            | "image/jpg"
            | "image/png"
            | "image/webp"
            | "image/heic"
            | "image/heif"
            | "image/heic-sequence"
            | "image/heif-sequence",
        ) => Some("image"),
        _ => None,
    }
}

pub fn admit(
    kinds: &[Option<String>],
    max_docs: usize,
    max_images: usize,
) -> Result<(&'static str, Vec<usize>)> {
    let mut docs = Vec::new();
    let mut images = Vec::new();
    for (i, kind) in kinds.iter().enumerate() {
        match kind.as_deref() {
            Some("pdf" | "office") => docs.push(i),
            Some("image") => images.push(i),
            _ => {}
        }
    }
    if !docs.is_empty() && !images.is_empty() {
        Err(invalid(
            "PDF、ODT、DOC、DOCX 可混合上傳；同一份公文的圖片請另批上傳",
        ))
    } else if docs.len() > max_docs {
        Err(invalid(&format!(
            "一次最多處理 {max_docs} 份文件（PDF／ODT／DOC／DOCX 合計）；請分批上傳"
        )))
    } else if images.len() > max_images {
        Err(invalid(&format!(
            "一次最多處理 {max_images} 張圖片；請分批上傳同一份公文"
        )))
    } else if !docs.is_empty() {
        Ok(("pdf", docs))
    } else if !images.is_empty() {
        Ok(("images", images))
    } else {
        Err(invalid(
            "請附加你自己上傳的 PDF、ODT、DOC、DOCX，或同一份公文的 JPG、PNG、WebP、HEIC 圖片",
        ))
    }
}

pub fn check_selection(ids: &[String], groups: &[Vec<String>], limit: usize) -> Result<()> {
    let selected: HashSet<_> = ids.iter().collect();
    let flat: Vec<_> = groups.iter().flatten().collect();
    if ids.is_empty()
        || ids.len() > limit
        || selected.len() != ids.len()
        || flat.len() != ids.len()
        || flat.into_iter().collect::<HashSet<_>>() != selected
        || groups.iter().any(Vec::is_empty)
    {
        return Err(invalid("附件分組與本次選取不符，請重新查詢。"));
    }
    Ok(())
}

pub fn check_prepared(ids: &[String], prepared: &[String]) -> Result<()> {
    if prepared.len() != ids.len()
        || prepared.iter().collect::<HashSet<_>>() != ids.iter().collect::<HashSet<_>>()
    {
        return Err(invalid("已驗證的來源與附件分組不符。"));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub(crate) page_ids: Vec<String>,
    pub(crate) reference_number: String,
    pub(crate) original_label: String,
    pub(crate) evidence_page_id: String,
    pub(crate) evidence_text: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub(crate) reference_number: String,
    pub(crate) main_pages: Vec<String>,
    pub(crate) attachments: Vec<Attachment>,
    pub(crate) related_reference_numbers: Vec<String>,
    pub(crate) unread_source_ids: Vec<String>,
}
impl Group {
    fn pages(&self) -> impl Iterator<Item = &String> {
        self.main_pages
            .iter()
            .chain(self.attachments.iter().flat_map(|l| &l.page_ids))
    }
    fn context_refs(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.related_reference_numbers
            .iter()
            .chain(
                self.attachments
                    .iter()
                    .filter(|l| !l.reference_number.is_empty())
                    .map(|l| &l.reference_number),
            )
            .filter(|v| seen.insert(v.as_str()))
            .cloned()
            .collect()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Name {
    pub(crate) page_ids: Vec<String>,
    pub(crate) title: String,
    pub(crate) evidence_page_id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grouping {
    pub(crate) groups: Vec<Group>,
    pub(crate) attachment_names: Vec<Name>,
    pub(crate) unassigned_source_ids: Vec<String>,
}

#[derive(Clone, Serialize)]
pub struct Span {
    pub(crate) source_id: String,
    pub(crate) start_line: usize,
    pub(crate) end_line: usize,
}
pub struct Source {
    pub id: String,
    pub lines: Vec<String>,
    pub structural_lines: HashSet<usize>,
}
pub struct Sources {
    pub(crate) by_id: HashMap<String, Source>,
    pub(crate) pages: HashMap<String, Span>,
}

fn page_number(line: &str) -> Option<&str> {
    let digits = line.strip_prefix("<page index=\"")?.strip_suffix("\">")?;
    if digits.is_empty() || !digits.bytes().all(|n| n.is_ascii_digit()) {
        return None;
    }
    let n = digits.trim_start_matches('0');
    Some(if n.is_empty() { "0" } else { n })
}

impl Sources {
    pub fn new(sources: Vec<Source>) -> Self {
        let mut pages = HashMap::new();
        let mut by_id = HashMap::new();
        for source in sources {
            let mut starts: Vec<_> = source
                .lines
                .iter()
                .enumerate()
                .filter_map(|(i, line)| {
                    let n = i + 1;
                    source
                        .structural_lines
                        .contains(&n)
                        .then(|| page_number(line).map(|p| (n, p)))
                        .flatten()
                })
                .collect();
            if starts.is_empty() && !source.lines.is_empty() {
                starts.push((1, "1"));
            }
            for (i, &(start_line, number)) in starts.iter().enumerate() {
                let end_line = starts
                    .get(i + 1)
                    .map_or(source.lines.len(), |(next, _)| next - 1);
                let span = Span {
                    source_id: source.id.clone(),
                    start_line,
                    end_line,
                };
                pages.insert(format!("{}:P{number}", source.id), span);
            }
            by_id.insert(source.id.clone(), source);
        }
        Self { by_id, pages }
    }
    fn body(&self, span: &Span) -> &[String] {
        &self.by_id[&span.source_id].lines[span.start_line - 1..span.end_line]
    }
}

#[derive(Serialize)]
pub struct Context {
    pub(crate) selected: Vec<(String, Vec<Span>)>,
    pub(crate) focus: Focus,
}
#[derive(Serialize)]
pub(crate) struct Focus {
    pub(crate) reference_number: String,
    pub(crate) primary_source_id: String,
    pub(crate) main_spans: Vec<Span>,
    pub(crate) related_reference_numbers: Vec<String>,
}
#[derive(Serialize)]
pub struct Verified {
    pub grouping: Grouping,
    pub contexts: Vec<Context>,
}

fn context(
    group: &Group,
    groups: &[Group],
    sources: &Sources,
    frequencies: &HashMap<&str, usize>,
) -> Result<Context> {
    let related = group.context_refs();
    let mut spans = Vec::<(String, Vec<Span>)>::new();
    let mut positions = HashMap::new();
    let mut seen = HashSet::new();
    let others = groups
        .iter()
        .filter(|g| related.contains(&g.reference_number));
    for id in std::iter::once(group).chain(others).flat_map(Group::pages) {
        if seen.insert(id) {
            let span = &sources.pages[id];
            let pos = *positions.entry(&span.source_id).or_insert_with(|| {
                spans.push((span.source_id.clone(), Vec::new()));
                spans.len() - 1
            });
            spans[pos].1.push(span.clone());
        }
    }
    let main: Vec<_> = group
        .main_pages
        .iter()
        .map(|id| &sources.pages[id])
        .collect();
    let primary = &main
        .iter()
        .min_by_key(|p| {
            let n = p
                .source_id
                .strip_prefix('S')
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(usize::MAX);
            (frequencies[p.source_id.as_str()], n)
        })
        .ok_or_else(|| invalid("公文分組引用重複或無效來源頁面。"))?
        .source_id;
    Ok(Context {
        selected: spans,
        focus: Focus {
            reference_number: group.reference_number.clone(),
            primary_source_id: primary.clone(),
            main_spans: main
                .into_iter()
                .filter(|s| &s.source_id == primary)
                .cloned()
                .collect(),
            related_reference_numbers: related,
        },
    })
}

pub fn verify(
    mut grouping: Grouping,
    sources: &Sources,
    unread: &HashSet<String>,
    presentation: impl Fn(&str) -> Result<String>,
) -> Result<Verified> {
    let mut refs = HashSet::new();
    if grouping
        .groups
        .iter()
        .any(|g| !refs.insert(normalized(&g.reference_number)))
    {
        return Err(invalid("同一發文字號重複分組，未使用重複結果。"));
    }
    let mut main_pages = HashSet::new();
    if grouping
        .groups
        .iter()
        .flat_map(|g| &g.main_pages)
        .any(|p| !main_pages.insert(p.clone()))
    {
        return Err(invalid(
            "不同公文的正文頁面重疊，無法按整頁拆分；請人工確認。",
        ));
    }

    let letters: HashMap<_, _> = grouping
        .groups
        .iter()
        .map(|g| (g.reference_number.clone(), g.main_pages.clone()))
        .collect();
    let mut covered = HashSet::new();
    let mut covered_pages = HashSet::new();
    let mut expected_names = HashSet::new();
    let mut frequencies: HashMap<&str, usize> = HashMap::new();
    let mut page_evidence = HashMap::new();
    for group in &mut grouping.groups {
        if group.main_pages.is_empty()
            || group.attachments.iter().any(|a| {
                a.page_ids.is_empty() == a.reference_number.trim().is_empty()
                    || a.evidence_text.is_empty()
                    || a.original_label.chars().count() > 40
            })
        {
            return Err(invalid("公文分組格式無效。"));
        }
        let own = &group.reference_number;
        let mut related = HashSet::new();
        group
            .related_reference_numbers
            .retain(|r| r != own && letters.contains_key(r) && related.insert(r.clone()));
        if group.attachments.iter().any(|l| {
            !l.reference_number.is_empty()
                && (&l.reference_number == own || !letters.contains_key(&l.reference_number))
        }) {
            return Err(invalid("附件函關聯包含本批不存在或自己的公文組。"));
        }
        let mut pages = HashSet::new();
        if group
            .pages()
            .any(|p| !pages.insert(p) || !sources.pages.contains_key(p))
        {
            return Err(invalid("公文分組引用重複或無效來源頁面。"));
        }
        if group
            .attachments
            .iter()
            .flat_map(|l| &l.page_ids)
            .any(|p| main_pages.contains(p))
        {
            return Err(invalid(
                "有本件文號的函文被當成無文號附件，未混用公文欄位。",
            ));
        }
        let mut linked = HashSet::new();
        if group
            .attachments
            .iter()
            .any(|l| !l.reference_number.is_empty() && !linked.insert(&l.reference_number))
        {
            return Err(invalid("同一附件函重複掛入母函，未產生重複下載。"));
        }
        for link in &group.attachments {
            if !group.main_pages.contains(&link.evidence_page_id) {
                return Err(invalid(
                    "附件歸屬證據不在本件公文正文，未借用另一函的附件清單。",
                ));
            }
            let evidence = normalized(&presentation(&link.evidence_text)?);
            if evidence.is_empty()
                || !literal_body(
                    &mut page_evidence,
                    &link.evidence_page_id,
                    sources,
                    &presentation,
                )?
                .contains(&evidence)
            {
                return Err(invalid("附件歸屬缺少本件逐字引用依據，未任意掛入公文組。"));
            }
            let label = normalized(&presentation(&link.original_label)?);
            if !label.is_empty() && !evidence.contains(&label) {
                return Err(invalid("附件原始編號缺少母函引用依據，未自行重新編號。"));
            }
            let target = letters
                .get(&link.reference_number)
                .filter(|_| !link.reference_number.is_empty())
                .unwrap_or(&link.page_ids);
            expected_names.insert(target.iter().cloned().collect::<BTreeSet<_>>());
        }
        if !group.unread_source_ids.iter().all(|s| unread.contains(s)) {
            return Err(invalid("未讀附件狀態與實際來源不符。"));
        }
        covered.extend(group.unread_source_ids.iter().cloned());
        for id in pages {
            covered.insert(sources.pages[id].source_id.clone());
            covered_pages.insert(id.clone());
        }
        let mut by_source: HashMap<&str, Vec<&Span>> = HashMap::new();
        for page in &group.main_pages {
            let span = &sources.pages[page];
            by_source.entry(&span.source_id).or_default().push(span);
        }
        for (sid, mut spans) in by_source {
            *frequencies.entry(sid).or_default() += 1;
            spans.sort_by_key(|s| s.start_line);
            let body: String = spans
                .iter()
                .flat_map(|s| sources.body(s))
                .map(|line| normalized(line))
                .collect();
            if own.is_empty() || !body.contains(&normalized(own)) {
                return Err(invalid("公文分組文號缺少本件原文證據。"));
            }
        }
    }
    let unknown: HashSet<_> = grouping.unassigned_source_ids.iter().cloned().collect();
    if unknown.len() != grouping.unassigned_source_ids.len()
        || !unknown.is_disjoint(&covered)
        || covered.union(&unknown).collect::<HashSet<_>>() != sources.by_id.keys().collect()
        || sources
            .pages
            .iter()
            .any(|(p, s)| !covered_pages.contains(p) && !unknown.contains(&s.source_id))
    {
        return Err(invalid(
            "公文分組未完整對應本次附件頁面，未使用不完整分組。",
        ));
    }
    let names: HashSet<_> = grouping
        .attachment_names
        .iter()
        .map(|n| n.page_ids.iter().cloned().collect::<BTreeSet<_>>())
        .collect();
    if names.len() != grouping.attachment_names.len() || names != expected_names {
        return Err(invalid(
            "附件正式名稱未唯一對應完整附件，未混用其他文件名稱。",
        ));
    }
    for name in &mut grouping.attachment_names {
        name.title = presentation(&name.title)?
            .trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
            .to_string();
        if name.title.is_empty() {
            continue;
        }
        if !name.page_ids.contains(&name.evidence_page_id) {
            return Err(invalid("附件正式名稱缺少附件本身的原文依據。"));
        }
        if !literal_body(
            &mut page_evidence,
            &name.evidence_page_id,
            sources,
            &presentation,
        )?
        .contains(&normalized(&name.title))
        {
            return Err(invalid(
                "附件正式名稱不是附件本身的逐字原文，未採用另取的簡稱。",
            ));
        }
    }
    let contexts = grouping
        .groups
        .iter()
        .map(|g| context(g, &grouping.groups, sources, &frequencies))
        .collect::<Result<_>>()?;
    Ok(Verified { grouping, contexts })
}

fn literal_body<'a>(
    cache: &'a mut HashMap<String, String>,
    id: &str,
    sources: &Sources,
    presentation: &impl Fn(&str) -> Result<String>,
) -> Result<&'a str> {
    if !cache.contains_key(id) {
        let body = sources.body(&sources.pages[id]).join("\n");
        cache.insert(id.to_owned(), normalized(&presentation(&body)?));
    }
    Ok(&cache[id])
}

/// Bind metadata to a complete, positively identified source set before the
/// downstream metadata verifier looks at the admitted primary letter's text.
pub fn analysis_document(
    payload: &serde_json::Value,
    sources: &HashSet<String>,
    presentation: impl Fn(&str) -> Result<String>,
) -> Result<(String, serde_json::Value)> {
    use serde_json::Value;
    if payload["calendar_contract_version"].as_u64() != Some(2) {
        return Err(invalid("行事曆契約版本必須為 2，未使用舊格式判讀。"));
    }
    let read = payload["read_source_ids"]
        .as_array()
        .ok_or_else(|| invalid("整組判讀未確認所有附件，請檢查；未使用部分內容冒充完整判讀。"))?;
    if read.len() != sources.len()
        || read
            .iter()
            .filter_map(Value::as_str)
            .collect::<HashSet<_>>()
            != sources.iter().map(String::as_str).collect()
    {
        return Err(invalid(
            "整組判讀未確認所有附件，請檢查；未使用部分內容冒充完整判讀。",
        ));
    }
    let primary = payload["primary_source_id"]
        .as_str()
        .filter(|s| sources.contains(*s));
    let Some(primary) = primary.filter(|_| payload["group_status"] == "related") else {
        return Err(invalid(
            "無法確認唯一主公文及附件關係，請人工確認或調整選取範圍。",
        ));
    };
    let data = payload["document"]
        .as_object()
        .ok_or_else(|| invalid("公文欄位格式無效。"))?;
    let present = |v: &Value| -> Result<Value> {
        match v {
            Value::Null => Ok(Value::Null),
            Value::String(s) => Ok(Value::String(presentation(s)?)),
            _ => Err(invalid("公文欄位格式無效。")),
        }
    };
    let mut display = serde_json::Map::new();
    for (k, v) in data {
        match k.as_str() {
            "evidence" => {}
            "filename_keywords" => {
                let keywords = v
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|word| {
                        if word.is_string() {
                            present(word)
                        } else {
                            Ok(word.clone())
                        }
                    })
                    .collect::<Result<Vec<_>>>()?;
                display.insert(k.clone(), Value::Array(keywords));
            }
            _ => {
                display.insert(k.clone(), present(v)?);
            }
        }
    }
    if let Some(evidence) = data.get("evidence").filter(|v| !v.is_null()) {
        let evidence = evidence
            .as_object()
            .ok_or_else(|| invalid("公文原文依據格式無效。"))?;
        let prepared = evidence
            .iter()
            .map(|(k, v)| Ok((k.clone(), present(v)?)))
            .collect::<Result<serde_json::Map<_, _>>>()?;
        display.insert(
            "subject".into(),
            prepared.get("subject").cloned().unwrap_or(Value::Null),
        );
        display.insert("evidence".into(), Value::Object(prepared));
    }
    Ok((primary.to_owned(), Value::Object(display)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn literal_markup_cannot_grant_a_page_or_skip_an_uncovered_page() {
        let sources = Sources::new(vec![Source {
            id: "S1".into(),
            lines: [
                "<page index=\"1\">",
                "許可A",
                "<page index=\"7\">",
                "識別文字",
                "<page index=\"03\">",
                "續頁",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            structural_lines: [1, 5].into_iter().collect(),
        }]);
        let group = |pages: &[&str]| {
            serde_json::from_value(json!({
                "groups": [{"reference_number":"許可A","main_pages":pages,"attachments":[],
                    "related_reference_numbers":[],"unread_source_ids":[]}],
                "attachment_names":[],"unassigned_source_ids":[],
            }))
            .unwrap()
        };
        let validate = |pages: &[&str]| {
            verify(
                group(pages),
                &sources,
                &HashSet::new(),
                |s| Ok(s.to_owned()),
            )
        };
        assert!(validate(&["S1:P1", "S1:P3"]).is_ok());
        assert!(validate(&["S1:P1", "S1:P7", "S1:P3"]).is_err());
        assert!(validate(&["S1:P1"]).is_err());
        assert_eq!(sources.pages["S1:P1"].end_line, 4);
    }

    #[test]
    fn exact_numeric_version_and_all_read_ids_are_required() {
        let ids = ["S1", "S2"].into_iter().map(String::from).collect();
        let input = json!({"calendar_contract_version":2,"read_source_ids":["S1","S2"],
            "group_status":"related","primary_source_id":"S2","document":{"subject":"錯字","evidence":{"subject":"引據標題"}}});
        let verify =
            |payload: &serde_json::Value| analysis_document(payload, &ids, |s| Ok(s.to_owned()));
        let (primary, fields) = verify(&input).unwrap();
        assert_eq!(primary, "S2");
        assert_eq!(fields["subject"], "引據標題");
        for (key, value) in [
            ("calendar_contract_version", json!(2.0)),
            ("calendar_contract_version", json!(true)),
            ("read_source_ids", json!(["S1", "S1"])),
            ("primary_source_id", json!("S9")),
            ("group_status", json!("needs_review")),
        ] {
            let mut incorrect = input.clone();
            incorrect[key] = value;
            assert!(verify(&incorrect).is_err());
        }
    }
}
