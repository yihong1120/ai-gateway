use crate::{CalendarRow, DESCRIPTION, REFERENCE, Result, SUBJECT, invalid};
use regex::Regex;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

const MARKER: &str = "[AI產生]";
static AI_TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\A(.*?)\[AI產生\](?:\((.+)\))?[。.]?\z").unwrap());
static WORK_HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^辦理事項：([^\r\n]+)$").unwrap());

pub(super) fn split_title(text: &str) -> Option<(&str, Option<&str>)> {
    let captures = AI_TITLE.captures(text.trim())?;
    Some((
        captures.get(1)?.as_str().trim_end(),
        captures.get(2).map(|c| c.as_str()),
    ))
}

fn fit_prefix(text: &str, budget: usize) -> &str {
    let mut len = text.len().min(budget);
    while !text.is_char_boundary(len) {
        len -= 1;
    }
    &text[..len]
}

pub fn format_ai_title(title: &str, project: Option<&str>) -> Result<(String, String)> {
    if title.trim().is_empty() || title.chars().any(|c| c < ' ') {
        return Err(invalid("事項名稱格式無效。"));
    }
    let mut base = title.trim().trim_end_matches('。');
    let mut old_project = None;
    while let Some((text, original_project)) = split_title(base) {
        old_project = old_project.or(original_project);
        base = text;
    }
    if base.is_empty() || base.contains(MARKER) {
        return Err(invalid("事項名稱的 AI 標記格式無效。"));
    }
    let project = project
        .filter(|s| !s.trim().is_empty())
        .or(old_project)
        .map(str::trim)
        .filter(|s| !s.contains(MARKER) && !s.chars().any(|c| c < ' '));
    let suffix = project.map_or_else(|| MARKER.to_owned(), |s| format!("{MARKER}({s})"));
    let full = format!("{base}{suffix}");
    if full.len() <= 200 {
        return Ok((full, String::new()));
    }
    let prefix = fit_prefix(base, 200usize.saturating_sub(suffix.len() + "…".len()));
    if prefix.is_empty() {
        return Err(invalid("事項名稱超過 EIP 名稱長度限制，未產生行程。"));
    }
    Ok((
        format!("{prefix}…{suffix}"),
        format!("事項名稱因 EIP 長度限制縮短；完整事項名稱：\n{full}"),
    ))
}

pub(super) fn fit_subject(row: &mut CalendarRow) -> Result<()> {
    let title = &row[SUBJECT];
    if title.len() <= 200 {
        return Ok(());
    }
    let (short, notice) = match split_title(title) {
        Some((base, project)) => format_ai_title(base, project)?,
        None => (
            format!("{}…", fit_prefix(title, 200 - "…".len())),
            format!("行事曆顯示標題因 EIP 字元限制縮短；完整主旨：\n{title}"),
        ),
    };
    row[DESCRIPTION] = format!("{notice}\n\n{}", row[DESCRIPTION]);
    row[SUBJECT] = short;
    Ok(())
}

pub(super) fn normalized(text: &str) -> String {
    text.replace("\r\n", "\n").trim().nfc().collect()
}

pub(super) fn work(text: &str) -> String {
    let text = normalized(text);
    text.strip_prefix("辦理")
        .map(|s| s.trim_start().to_owned())
        .unwrap_or(text)
}

pub(super) fn dedup_key(row: &CalendarRow) -> (CalendarRow, Option<String>) {
    let mut key = row.clone();
    let Some((heading, _)) = row[DESCRIPTION].split_once("\n\n公文內容：\n") else {
        return (key, None);
    };
    let Some((title, project)) = split_title(&row[SUBJECT]) else {
        return (key, None);
    };
    if row[REFERENCE].trim().is_empty() {
        return (key, None);
    }
    let (name, project) = title_components(title, project);
    key[SUBJECT] = name;
    if let Some(action) = WORK_HEADING.captures(heading).and_then(|caps| caps.get(1)) {
        key[DESCRIPTION].replace_range(action.range(), &work(action.as_str()));
    }
    (key, Some(project))
}

fn title_components(title: &str, project: Option<&str>) -> (String, String) {
    let project = normalized(project.unwrap_or(""));
    let mut name = work(title);
    if !project.is_empty() {
        for (open, close) in [('「', '」'), ('『', '』'), ('“', '”'), ('"', '"')] {
            if let Some(rest) = name.strip_prefix(&format!("{open}{project}{close}")) {
                name = format!("{project}{rest}");
                break;
            }
        }
    }
    (name, project)
}

#[cfg(any(feature = "discovery", all(feature = "catalog", feature = "python")))]
pub(super) fn identity_title(text: &str) -> (String, Option<String>) {
    let normalized = normalized(text);
    if let Some((title, project)) = split_title(&normalized) {
        let (work, project) = title_components(title, project);
        (work, Some(project))
    } else {
        (normalized, None)
    }
}
