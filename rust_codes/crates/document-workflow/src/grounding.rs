//! Verify document metadata against the primary source chosen by the cloud reader.
use chrono::{Datelike, NaiveDate};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{Result, invalid};

#[derive(Deserialize)]
pub struct Request {
    pub document: Value,
    pub source: String,
    pub model: String,
    pub extraction_source: Option<String>,
    pub validate_calendar_description: bool,
}

fn whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

pub(crate) fn normalized(text: &str) -> String {
    text.chars().filter(|c| !whitespace(*c)).collect()
}

fn cjk(c: char) -> bool {
    ('\u{3400}'..='\u{9fff}').contains(&c)
}

fn clean(raw: &Value, max: usize, verbatim: bool) -> Option<String> {
    let raw = raw.as_str()?;
    if raw.chars().count() > max * 4
        || raw
            .chars()
            .any(|c| c < ' ' && !matches!(c, '\t' | '\r' | '\n'))
    {
        return None;
    }
    let value = if verbatim {
        raw.trim_matches(whitespace)
            .replace("\r\n", "\n")
            .replace('\r', "\n")
    } else {
        let mut value = String::new();
        for word in raw.split(whitespace).filter(|s| !s.is_empty()) {
            if !value.is_empty()
                && !(value.chars().next_back().is_some_and(cjk) && word.starts_with(cjk))
            {
                value.push(' ');
            }
            value.push_str(word);
        }
        value
    };
    (!value.is_empty() && value.chars().count() <= max).then_some(value)
}

struct Evidence<'a> {
    document: &'a Value,
    quotes: &'a Value,
    source: String,
}

impl Evidence<'_> {
    fn field(
        &self,
        name: &str,
        max: usize,
        required: bool,
        literal: bool,
    ) -> Result<Option<String>> {
        let Some(value) =
            clean(&self.document[name], max, false).filter(|s| s != "未載明" && s != "未指定")
        else {
            return if required {
                Err(invalid(&format!("cloud required field {name} is missing")))
            } else {
                Ok(None)
            };
        };
        let quote = clean(&self.quotes[name], 1200, true).map(|s| normalized(&s));
        if quote.is_some_and(|q| !q.is_empty() && self.source.contains(&q))
            && (!literal || self.source.contains(&normalized(&value)))
        {
            return Ok(Some(value));
        }
        if required {
            Err(invalid(&format!(
                "cloud required field {name} lacks source evidence"
            )))
        } else {
            Ok(None)
        }
    }
}

fn verified_description(document: &Value, source: &str) -> Result<(String, String)> {
    let info = &document["calendar_description"];
    if !info.is_object() {
        return Err(invalid("cloud calendar description is missing"));
    }
    let verbatim = match info["mode"].as_str() {
        Some("verbatim") => true,
        Some("generated") => false,
        _ => return Err(invalid("cloud calendar description mode is invalid")),
    };
    let description = clean(&info["value"], if verbatim { 30000 } else { 4000 }, true)
        .filter(|s| s != "未載明" && s != "未指定")
        .ok_or_else(|| invalid("cloud calendar description value is missing"))?;
    let parts = info["evidence"]
        .as_array()
        .filter(|items| (1..=if verbatim { 128 } else { 12 }).contains(&items.len()))
        .ok_or_else(|| invalid("cloud calendar description evidence is invalid"))?;
    if source.is_empty() {
        return Err(invalid("cloud calendar description source is empty"));
    }
    let mut remaining = source;
    let mut joined = String::new();
    for item in parts {
        let quote = clean(item, if verbatim { 30000 } else { 1200 }, true)
            .map(|s| normalized(&s))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("cloud calendar description lacks source evidence"))?;
        let pos = remaining
            .find(&quote)
            .ok_or_else(|| invalid("cloud calendar description lacks source evidence"))?;
        remaining = &remaining[pos + quote.len()..];
        joined.push_str(&quote);
    }
    if verbatim {
        if joined != normalized(&description) {
            return Err(invalid("cloud verbatim calendar description is incomplete"));
        }
        Ok((description, String::new()))
    } else {
        Ok((String::new(), description))
    }
}

fn code(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '⁰' | '¹' | '²' | '³' | '⁴'..='⁹' | '₀'..='₉')
}
fn adjoining(first: Option<char>, second: Option<char>) -> bool {
    first.is_some_and(|c| {
        code(c)
            || c == '_'
            || c == '-'
            || (matches!(c, '.' | '/' | '／' | '+') && second.is_some_and(code))
    })
}
pub(crate) fn matches_at(text: &str, term: &str, pos: usize) -> bool {
    if !text[pos..].starts_with(term) {
        return false;
    }
    let mut left = text[..pos].chars().rev();
    let mut right = text[pos + term.len()..].chars();
    !(term.starts_with(code) && adjoining(left.next(), left.next())
        || term.ends_with(code) && adjoining(right.next(), right.next()))
}
fn has_term(text: &str, term: &str) -> bool {
    !term.is_empty() && text.char_indices().any(|(i, _)| matches_at(text, term, i))
}
fn composed(text: &str, terms: &[String], pos: usize, remaining: usize) -> bool {
    if pos == text.len() {
        return true;
    }
    if remaining == 0 {
        return false;
    }
    terms.iter().any(|t| {
        if !matches_at(text, t, pos) {
            return false;
        }
        let end = pos + t.len();
        composed(text, terms, end, remaining - 1)
            || text[end..].chars().next().is_some_and(|sep| {
                matches!(sep, ' ' | '、')
                    && end + sep.len_utf8() < text.len()
                    && composed(text, terms, end + sep.len_utf8(), remaining - 1)
            })
    })
}
fn filename(summary: String, raw: &Value, subject: &str) -> (String, Vec<String>) {
    let mut terms = Vec::new();
    if let Some(items) = raw.as_array() {
        for item in items.iter().take(4) {
            if let Some(t) = clean(item, 24, false)
                && t.chars().any(char::is_alphanumeric)
                && has_term(subject, &t)
                && !terms.contains(&t)
            {
                terms.push(t);
            }
        }
    }
    if terms.is_empty() {
        return (
            if has_term(subject, &summary) {
                summary
            } else {
                String::new()
            },
            terms,
        );
    }
    let mut candidates = vec![String::new()];
    for term in &terms {
        for i in 0..candidates.len() {
            let prev = &candidates[i];
            if has_term(prev, term) {
                continue;
            }
            let sep = if prev.ends_with(code) && term.starts_with(code) {
                " "
            } else {
                ""
            };
            let candidate = format!("{prev}{sep}{term}");
            if candidate.chars().count() <= 24 {
                candidates.push(candidate);
            }
        }
    }
    if !summary.is_empty() && composed(&summary, &terms, 0, terms.len()) {
        candidates.push(summary.clone());
    }
    let rank = |s: &str| {
        (
            terms.iter().map(|t| has_term(s, t)).collect::<Vec<_>>(),
            s == summary,
            std::cmp::Reverse(s.chars().count()),
        )
    };
    // Python's max() retains the first item when equal.
    let best = candidates
        .iter()
        .rev()
        .max_by_key(|s| rank(s))
        .unwrap()
        .clone();
    (best, terms)
}

pub fn verify(request: &Request) -> Result<Value> {
    let document = &request.document;
    if !document["evidence"].is_object() {
        return Err(invalid("cloud document lacks evidence"));
    }
    let evidence = Evidence {
        document,
        quotes: &document["evidence"],
        source: normalized(&request.source),
    };
    let issued = evidence.field("issued_date", 10, true, false)?.unwrap();
    let date = NaiveDate::parse_from_str(&issued, "%Y-%m-%d")
        .ok()
        .filter(|d| {
            d.year() >= 1000 && d.year() <= 9999 && d.format("%Y-%m-%d").to_string() == issued
        })
        .ok_or_else(|| invalid("cloud issued date is invalid"))?;
    let claimed = date.year() - 1911;
    let year = if claimed < 1911 { date.year() } else { claimed };
    let roc = if claimed < 1911 {
        claimed
    } else {
        claimed - 1911
    };
    let m = date.month();
    let d = date.day();
    if NaiveDate::from_ymd_opt(year, m, d).is_none() {
        return Err(invalid("day is out of range for month"));
    }
    let reference = evidence
        .field("reference_number", 160, true, true)?
        .unwrap();
    let subject = evidence.field("subject", 1200, true, true)?.unwrap();
    let (explanation, generated) = if request.validate_calendar_description {
        let pair = verified_description(document, &evidence.source)?;
        if normalized(if pair.0.is_empty() { &pair.1 } else { &pair.0 }) == normalized(&subject) {
            return Err(invalid("cloud calendar description duplicates the subject"));
        }
        pair
    } else {
        (String::new(), String::new())
    };
    let mut title = String::new();
    let mut terms = Vec::new();
    if subject.chars().count() > 32 {
        let quote = document["evidence"]
            .get("filename_subject")
            .cloned()
            .unwrap_or_else(|| json!(subject));
        let basis = json!({"filename_subject":quote});
        let fields = Evidence {
            document,
            quotes: &basis,
            source: normalized(&subject),
        };
        title = fields
            .field("filename_subject", 24, false, false)?
            .filter(|s| s.chars().any(char::is_alphanumeric))
            .unwrap_or_default();
        if let Some(raw) = document.get("filename_keywords") {
            (title, terms) = filename(title, raw, &subject);
        }
    }
    let mut out = Map::new();
    for (key, cap) in [
        ("recipient", 400),
        ("handler_name", 80),
        ("handling_unit", 240),
        ("contact_phone", 120),
        ("contact_email", 200),
        ("sender_address", 400),
        ("primary_recipients", 800),
    ] {
        out.insert(
            key.into(),
            json!(
                evidence
                    .field(key, cap, false, true)?
                    .unwrap_or_else(|| "未載明".into())
            ),
        );
    }
    let mut result = json!({
        "issued":{"roc":format!("{roc:03}/{m:02}/{d:02}"),"compact_roc":format!("{roc:03}{m:02}{d:02}"),
            "gregorian":format!("{year:04}/{m:02}/{d:02}")},
        "reference_number":reference,"subject":subject,"extraction_source":request.extraction_source.as_deref()
            .filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("雲端模型 {} 直接讀取 PDF",request.model)),
        "explanation":explanation,"generated_description":generated,"filename_subject":title,"filename_keywords":terms,
        "calendar_subject":evidence.field("calendar_subject",1200,false,false)?.unwrap_or_default()
    });
    result.as_object_mut().unwrap().extend(out);
    Ok(result)
}
