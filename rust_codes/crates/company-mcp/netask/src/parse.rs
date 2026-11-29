use super::{Error, Result};
use chrono::{Datelike, NaiveDate, NaiveDateTime};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{Read, Seek},
    path::Path,
    sync::LazyLock,
};

static VARIABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bvar\s+data\s*=\s*").unwrap());
static DAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^new Date\(\s*([0-9]{4}),\s*([0-9]{1,2}),\s*([0-9]{1,2}),\s*0,\s*0,\s*0\s*\)$")
        .unwrap()
});
static PERCENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"%u([0-9a-fA-F]{4})|%([0-9a-fA-F]{2})").unwrap());
pub fn folder(f: &str) -> bool {
    matches!(f, "inbox" | "sign" | "notify" | "sent")
}
pub fn window(a: &str, b: &str, max: i64) -> Result<(NaiveDate, NaiveDate)> {
    fn date(v: &str) -> Result<NaiveDate> {
        let d = NaiveDate::parse_from_str(v, "%Y-%m-%d").map_err(|_| Error::Invalid)?;
        if d.year() < 1 || v.len() != 10 || d.format("%Y-%m-%d").to_string() != v {
            return Err(Error::Invalid);
        }
        Ok(d)
    }
    let (a, b) = (date(a)?, date(b)?);
    if !(0..=max).contains(&(b - a).num_days()) {
        return Err(Error::Invalid);
    }
    Ok((a, b))
}
fn scalar(v: &Value) -> Result<String> {
    match v {
        Value::String(x) => Ok(x.clone()),
        Value::Number(x) => Ok(x.to_string()),
        _ => Err(Error::Invalid),
    }
}
fn count(v: &Value, max: usize) -> Result<usize> {
    let n = scalar(v)?.parse().map_err(|_| Error::Invalid)?;
    if n > max {
        return Err(Error::Limit);
    }
    Ok(n)
}
fn rows(v: &Value) -> Result<&[Value]> {
    v.as_array()
        .filter(|r| !r.is_empty())
        .map(|r| &r[1..])
        .ok_or(Error::Invalid)
}
pub fn rpc(text: &str, success: u8, strict: bool) -> Result<Value> {
    let start = VARIABLE.find(text).ok_or(Error::Authentication)?.end();
    let src = &text[start..];
    let cooked;
    let src = if strict || !src.chars().any(|c| c < ' ') {
        src
    } else {
        let (mut quoted, mut backslash) = (false, false);
        let mut out = String::with_capacity(src.len());
        for c in src.chars() {
            if quoted && c < ' ' {
                out.push_str(&format!("\\u{:04x}", c as u32));
                backslash = false;
                continue;
            }
            if !backslash && c == '"' {
                quoted = !quoted
            }
            backslash = quoted && !backslash && c == '\\';
            out.push(c);
        }
        cooked = out;
        &cooked
    };
    let v = serde_json::Deserializer::from_str(src)
        .into_iter::<Value>()
        .next()
        .ok_or(Error::Invalid)?
        .map_err(|_| Error::Invalid)?;
    if !v.is_array() || !v[0].is_array() || scalar(&v[0][0])? != success.to_string() {
        return Err(if success == 1 {
            Error::Authentication
        } else {
            Error::Invalid
        });
    }
    Ok(v)
}
pub fn unescape(text: &str) -> Result<String> {
    let mut out = vec![];
    let mut offset = 0;
    for m in PERCENT.captures_iter(text) {
        let whole = m.get(0).unwrap();
        out.extend(text[offset..whole.start()].encode_utf16());
        out.push(
            u16::from_str_radix(m.get(1).or_else(|| m.get(2)).unwrap().as_str(), 16)
                .map_err(|_| Error::Invalid)?,
        );
        offset = whole.end()
    }
    out.extend(text[offset..].encode_utf16());
    String::from_utf16(&out).map_err(|_| Error::Invalid)
}

pub fn documents(raw: &Value, folder: &str) -> Result<Value> {
    let source = rows(raw)?;
    if source.len() == 1
        && source[0].as_array().is_some_and(|r| r.len() >= 18)
        && source[0][0] == ""
    {
        return Ok(json!([]));
    }
    let mut out = vec![];
    for r in source {
        let row = r
            .as_array()
            .filter(|v| v.len() >= 20)
            .ok_or(Error::Invalid)?;
        let id = scalar(&row[0])?;
        if id.is_empty() || !id.bytes().all(|x| x.is_ascii_digit()) {
            return Err(Error::Invalid);
        }
        let due = if folder == "inbox" {
            scalar(&row[8])?
        } else {
            String::new()
        };
        if !due.is_empty()
            && NaiveDate::parse_from_str(&due, "%Y-%m-%d").is_err()
            && NaiveDateTime::parse_from_str(&due.replace('T', " "), "%Y-%m-%d %H:%M:%S%.f")
                .is_err()
            && chrono::DateTime::parse_from_rfc3339(&due).is_err()
        {
            return Err(Error::Invalid);
        }
        let unread = if folder == "sent" {
            None
        } else {
            match scalar(&row[9])?.as_str() {
                "0" => Some(false),
                "1" => Some(true),
                _ => None,
            }
        };
        out.push(json!({"id":id,"subject":scalar(&row[3])?,"date":scalar(&row[7])?,"folder":folder,"unread":unread,"status":scalar(&row[10])?,"due_date":due,"flow_number":scalar(&row[18])?}))
    }
    Ok(json!(out))
}
pub fn document_detail(raw: &Value) -> Result<Value> {
    let rows = rows(raw)?;
    let main = rows
        .first()
        .and_then(Value::as_array)
        .filter(|r| r.len() >= 18)
        .ok_or(Error::Invalid)?;
    let n = if main[17].is_null() || main[17] == "" {
        0
    } else {
        count(&main[17], 100)?
    };
    if rows.len() < n + 1 {
        return Err(Error::Invalid);
    }
    let source = scalar(&main[13])?;
    if source.chars().count() > 500_000 {
        return Err(Error::Limit);
    }
    let mut values = HashMap::new();
    for line in source.split('\u{1}') {
        if let Some((k, v)) = line.split_once('=') {
            if k.len() <= 64
                && k.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            {
                values.insert(k, unescape(v)?);
            }
        }
    }
    let mut fields = vec![];
    let get = |k: &str| values.get(k).map(String::as_str).unwrap_or("").trim();
    for (key, label) in [
        ("Text7", "工區"),
        ("Text1", "發文單位"),
        ("Text6", "發文字號"),
        ("TextArea1", "本文主旨"),
        ("TextArea2", "說明"),
        ("TextArea3", "備註"),
    ] {
        let v = get(key);
        if !v.is_empty() {
            fields.push(json!({"label":label,"value":v}))
        }
    }
    for (keys, label, index) in [
        (["Select1", "Select2", "Select3"], "收文日期", 1),
        (["Select12", "Select13", "Select14"], "發文日期", 3),
    ] {
        let [y, m, d] = keys.map(get);
        if !y.is_empty() && !m.is_empty() && !d.is_empty() {
            fields.insert(
                index.min(fields.len()),
                json!({"label":label,"value":format!("{y}年{m}月{d}日")}),
            )
        }
    }
    let mut attachments = vec![];
    for r in &rows[1..1 + n] {
        if let Some(row) = r.as_array().filter(|v| v.len() >= 7) {
            let name = scalar(&row[2])?;
            if Path::new(&name)
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| {
                    ["pdf", "doc", "docx", "odt"]
                        .iter()
                        .any(|s| e.eq_ignore_ascii_case(s))
                })
            {
                attachments.push(json!({"name":name,"url":scalar(&row[3])?}))
            }
        }
    }
    Ok(json!({"fields":fields,"attachments":attachments}))
}
pub fn occurrences(data: &Value, a: NaiveDate, b: NaiveDate) -> Result<Value> {
    let source = rows(data)?;
    if source.len() > 500 {
        return Err(Error::Limit);
    }
    let mut out = vec![];
    for r in source {
        let row = r
            .as_array()
            .filter(|r| matches!(r.len(), 20 | 21))
            .ok_or(Error::Invalid)?;
        let js = row[7].as_str().ok_or(Error::Invalid)?;
        let m = DAY.captures(js).ok_or(Error::Invalid)?;
        let d = NaiveDate::from_ymd_opt(
            m[1].parse().map_err(|_| Error::Invalid)?,
            m[2].parse::<u32>().map_err(|_| Error::Invalid)? + 1,
            m[3].parse().map_err(|_| Error::Invalid)?,
        )
        .ok_or(Error::Invalid)?;
        let subject = unescape(row[6].as_str().ok_or(Error::Invalid)?)?;
        if subject.trim().is_empty() || subject.chars().count() > 2000 {
            return Err(Error::Invalid);
        }
        let all = match scalar(&row[8])?.as_str() {
            "0" => false,
            "1" => true,
            _ => return Err(Error::Invalid),
        };
        let clock = |val: &Value| -> Result<Value> {
            if all {
                return Ok(Value::Null);
            }
            let v = scalar(val)?;
            if v.len() > 4 || v.is_empty() || !v.bytes().all(|x| x.is_ascii_digit()) {
                return Err(Error::Invalid);
            }
            let n = count(val, 1440)?;
            Ok(json!(format!("{:02}:{:02}", n / 60, n % 60)))
        };
        let (start, end) = (clock(&row[9])?, clock(&row[10])?);
        if d >= a && d <= b {
            let w = ["一", "二", "三", "四", "五", "六", "日"]
                [d.weekday().num_days_from_monday() as usize];
            out.push(json!({"id":scalar(&row[2])?,"subject":subject,"date":d.to_string(),"weekday":format!("星期{w}"),"all_day":all,"start_time":start,"end_time":end}))
        }
    }
    out.sort_by(|x, y| for_fields(x).cmp(&for_fields(y)));
    Ok(json!(out))
}
fn for_fields(v: &Value) -> (&str, &str, &str) {
    (
        v["date"].as_str().unwrap_or(""),
        v["start_time"].as_str().unwrap_or(""),
        v["subject"].as_str().unwrap_or(""),
    )
}
pub fn calendar_detail(data: &Value, id: &str) -> Result<Value> {
    calendar_detail_rows(rows(data)?, id)
}

/// Decode authenticated detail rows after the Netask RPC status header was checked.
pub fn calendar_detail_rows(rows: &[Value], id: &str) -> Result<Value> {
    if rows.len() < 2
        || rows[0].as_array().is_none_or(|r| r.len() < 43)
        || rows[0][0] != id
        || rows[1].as_array().is_none_or(|r| r.len() != 1)
    {
        return Err(Error::Invalid);
    }
    let n = count(&rows[1][0], 50)?;
    if rows.len() < n + 2 {
        return Err(Error::Invalid);
    }
    let mut attachments = vec![];
    for r in &rows[2..n + 2] {
        if r.as_array().is_none_or(|r| r.len() != 7) {
            return Err(Error::Invalid);
        }
        let (name, url) = (scalar(&r[2])?, scalar(&r[3])?);
        if name.is_empty() || url.is_empty() {
            return Err(Error::Invalid);
        }
        attachments.push(json!({"name":name,"url":url}))
    }
    Ok(
        json!({"subject":unescape(&scalar(&rows[0][8])?)?,"description":unescape(&scalar(&rows[0][14])?)?,"attachments":attachments}),
    )
}

pub fn office<R: Read + Seek>(suffix: &str, stream: R) -> Result<bool> {
    let mut z = zip::ZipArchive::new(stream).map_err(|_| Error::Invalid)?;
    if z.len() > 3000 {
        return Err(Error::Limit);
    }
    let mut doc = false;
    let mut types = false;
    let mut manifest = false;
    let mut mime = false;
    for i in 0..z.len() {
        let mut item = z.by_index(i).map_err(|_| Error::Invalid)?;
        let s = item.name().map_err(|_| Error::Invalid)?.into_owned();
        let lower = s.to_lowercase();
        if item.encrypted()
            || lower.ends_with("vbaproject.bin")
            || (suffix == "odt" && (lower.starts_with("basic/") || lower.starts_with("scripts/")))
        {
            return Ok(false);
        }
        match s.as_str() {
            "word/document.xml" => doc = true,
            "[Content_Types].xml" => types = true,
            "META-INF/manifest.xml" => manifest = true,
            "mimetype" if suffix == "odt" && item.size() < 100 => {
                let mut raw = vec![];
                item.read_to_end(&mut raw).map_err(|_| Error::Invalid)?;
                mime = raw == b"application/vnd.oasis.opendocument.text"
            }
            _ => {}
        }
    }
    Ok(if suffix == "docx" {
        doc && types
    } else {
        mime && manifest
    })
}
