//! Calendar estimates use only the verified quotation selected for this event.
use chrono::{Datelike, Days, NaiveDate, NaiveTime, Weekday};
use fancy_regex::Regex as PeriodRegex;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

const WRONG_PERIOD: &str = "相對期限的天數、起算條件或計日方式與原文不符。";
const WRONG_RANGE: &str = "相對期限推估不能取代原文明示的持續區間。";
const WRONG_TIME: &str = "AI 暫排起訖無效；須保留已知日期，未載結束日最多暫排至次日。";
const RECEIVED: &str = "EIP 收文日期";
pub(super) fn space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}
pub(super) fn normalized(v: &str) -> String {
    v.nfkc().filter(|c| !space(*c)).collect()
}

static DECIMAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{Nd}$").unwrap());
fn decimal(c: char) -> Option<u32> {
    if let Some(n) = c.to_digit(10) {
        return Some(n);
    }
    let mut buffer = [0; 4];
    if !DECIMAL.is_match(c.encode_utf8(&mut buffer)) {
        return None;
    }
    let mut start = c as u32;
    while let Some(prev) = start.checked_sub(1).and_then(char::from_u32) {
        if !DECIMAL.is_match(prev.encode_utf8(&mut buffer)) {
            break;
        }
        start -= 1;
    }
    Some((c as u32 - start) % 10)
}
pub(super) fn number(v: &str) -> Option<u64> {
    v.chars().try_fold(0u64, |count, c| {
        Some(
            count
                .saturating_mul(10)
                .saturating_add(u64::from(decimal(c)?)),
        )
    })
}
fn integer(v: &str) -> Option<u64> {
    if let Some(n) = number(v) {
        return Some(n);
    }
    let mut total = 0;
    let mut digit = 0;
    for c in v.chars() {
        let unit = match c {
            '十' | '拾' => 10,
            '百' | '佰' => 100,
            '千' | '仟' => 1000,
            _ => 0,
        };
        if unit != 0 {
            total += digit.max(1) * unit;
            digit = 0;
            continue;
        }
        digit = match c {
            '零' => 0,
            '一' | '壹' => 1,
            '二' | '兩' | '貳' => 2,
            '三' | '參' => 3,
            '四' | '肆' => 4,
            '五' | '伍' => 5,
            '六' | '陸' => 6,
            '七' | '柒' => 7,
            '八' | '捌' => 8,
            '九' | '玖' => 9,
            _ => return None,
        };
    }
    Some(total + digit)
}

pub fn form_date(value: &str) -> Option<String> {
    static FORM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{2,4})年(\d{1,2})月(\d{1,2})日$").unwrap());
    let norm = normalized(value);
    let m = FORM.captures(&norm)?;
    let y = number(&m[1])? as i32;
    let y = if y < 1911 { y + 1911 } else { y };
    NaiveDate::from_ymd_opt(y, number(&m[2])? as u32, number(&m[3])? as u32).map(|d| d.to_string())
}

pub(super) fn parse_date(s: &str) -> Result<NaiveDate, &'static str> {
    const INVALID: &str = "日期格式無效。";
    // date.fromisoformat accepts the basic and extended ISO calendar and week forms.
    static ISO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^[0-9]{4}(?:-[0-9]{2}-[0-9]{2}|[0-9]{4}|-W[0-9]{2}(?:-[1-7])?|W[0-9]{2}[1-7]?)$",
        )
        .unwrap()
    });
    if !ISO.is_match(s) || s.starts_with("0000") {
        return Err(INVALID);
    }
    let compact = s.replace('-', "");
    let date = if compact.as_bytes()[4] == b'W' {
        let week = if compact.len() == 7 {
            compact + "1"
        } else {
            compact
        };
        NaiveDate::parse_from_str(&week, "%GW%V%u")
    } else {
        NaiveDate::parse_from_str(&compact, "%Y%m%d")
    }
    .map_err(|_| INVALID)?;
    if !(1..=9999).contains(&date.year()) {
        return Err("日期格式無效。");
    }
    Ok(date)
}

pub fn receipt_anchor(
    received: Option<&str>,
    receipt_reference: &str,
    reference: &str,
    issued: &str,
    today: &str,
) -> Result<Option<String>, &'static str> {
    let Some(received) = received.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if receipt_reference.is_empty() || normalized(receipt_reference) != normalized(reference) {
        return Ok(None);
    }
    let value = parse_date(received)?;
    if value < parse_date(issued)? || value > parse_date(today)? {
        return Ok(None);
    }
    Ok(Some(received.to_owned()))
}

#[derive(Deserialize)]
pub struct Spec {
    #[serde(default)]
    pub anchor: String,
    pub days: u32,
    pub day_type: String,
    pub include_anchor_day: bool,
}
pub(super) fn pattern(anchor: &str) -> PeriodRegex {
    PeriodRegex::new(&format!("{anchor}{}",r"[^。；;]{0,32}?(?<![0-9年月./-])([0-9零一二兩三四五六七八九十百千壹貳參肆伍陸柒捌玖拾佰仟]+)(?:個)?(工作日|工作天|曆日|日曆天|日|天|週|星期)")).unwrap()
}
static RECEIPT_PERIOD: LazyLock<PeriodRegex> = LazyLock::new(|| {
    pattern(r"(?:文到|函到|收文|送達|收到(?:本函|本公文)?|收受(?:本函|本公文)?|接獲本函)")
});
static ISSUE_PERIOD: LazyLock<PeriodRegex> = LazyLock::new(|| pattern(r"(?:發文|發函|函發)"));
static INCLUSIVE: LazyLock<PeriodRegex> =
    LazyLock::new(|| PeriodRegex::new(r"(?<!不)含(?:當|收文|發文)日|當日計入").unwrap());
pub(crate) fn contains_relative_period(evidence: &str) -> crate::Result<bool> {
    let norm = normalized(evidence);
    Ok(RECEIPT_PERIOD.is_match(&norm)? || ISSUE_PERIOD.is_match(&norm)?)
}
pub fn matches(evidence: &str, spec: &Spec) -> bool {
    let norm = normalized(evidence);
    let pattern = if spec.anchor == "receipt" {
        &RECEIPT_PERIOD
    } else {
        &ISSUE_PERIOD
    };
    let mut found = false;
    for m in pattern.captures_iter(&norm) {
        let Ok(m) = m else { return false };
        let Some(count) = integer(m.get(1).unwrap().as_str()) else {
            return false;
        };
        let unit = m.get(2).unwrap().as_str();
        let days = count.saturating_mul(if matches!(unit, "週" | "星期") {
            7
        } else {
            1
        });
        let kind = if matches!(unit, "工作日" | "工作天") {
            "working_days"
        } else {
            "calendar_days"
        };
        if days != u64::from(spec.days) || spec.day_type != kind {
            return false;
        }
        found = true;
    }
    found && INCLUSIVE.is_match(&norm).ok() == Some(spec.include_anchor_day)
}

fn workday(d: NaiveDate) -> bool {
    !matches!(d.weekday(), Weekday::Sat | Weekday::Sun)
}
pub fn add_days(anchor: &str, spec: &Spec) -> Result<String, &'static str> {
    let mut date = parse_date(anchor)?;
    if !(1..=3660).contains(&spec.days) {
        return Err("相對期限的天數無法核對。");
    }
    let working = spec.day_type == "working_days";
    let mut remaining =
        spec.days - u32::from(spec.include_anchor_day && (!working || workday(date)));
    if !working {
        date = date
            .checked_add_days(Days::new(u64::from(remaining)))
            .ok_or("日期超出範圍。")?
    } else {
        while remaining > 0 {
            date = date.succ_opt().ok_or("日期超出範圍。")?;
            if workday(date) {
                remaining -= 1
            }
        }
    }
    if date.year() > 9999 {
        return Err("日期超出範圍。");
    }
    Ok(date.to_string())
}

pub fn estimate(
    evidence: &str,
    spec: &Spec,
    start: &Value,
    end: &Value,
    issued: &str,
    receipt: Option<(&str, &str, &str, &str)>,
) -> Result<Value, &'static str> {
    if !matches(evidence, spec) {
        return Err(WRONG_PERIOD);
    }
    if !end.is_null() && end != &json!("") && end != start {
        return Err(WRONG_RANGE);
    }
    let received = if spec.anchor == "receipt"
        && let Some((date, reference, actual, today)) = receipt
    {
        receipt_anchor(Some(date), reference, actual, issued, today)?
    } else {
        None
    };
    let (anchor, source) = if spec.anchor == "receipt" {
        received.as_deref().map_or(
            (issued, "公文發文日期（暫代送達日，實際送達日待確認）"),
            |d| (d, RECEIVED),
        )
    } else {
        (issued, "公文發文日期")
    };
    let deadline = add_days(anchor, spec)?;
    Ok(
        json!({"anchor_date":anchor,"anchor_source":source,"deadline":deadline,"source_digest":format!("{:x}",Sha256::digest(evidence.as_bytes()))}),
    )
}

#[derive(Deserialize)]
pub struct Tentative {
    start_time: String,
    end_date: String,
    end_time: String,
    reason: String,
}
fn six_significant(value: f64) -> String {
    let scientific = format!("{value:.5e}");
    let (digits, exp) = scientific.split_once('e').unwrap();
    let exponent: i32 = exp.parse().unwrap();
    if !(-4..6).contains(&exponent) {
        return format!(
            "{}e{:+03}",
            digits.trim_end_matches('0').trim_end_matches('.'),
            exponent
        );
    }
    let fixed = format!("{:.*}", (5 - exponent) as usize, value);
    if fixed.contains('.') {
        fixed.trim_end_matches('0').trim_end_matches('.').into()
    } else {
        fixed
    }
}
pub fn schedule(mut row: Value, suggestion: &Tentative) -> Result<Value, &'static str> {
    let text = |key: &str| row[key].as_str().unwrap_or_default();
    let date = |s: &str, format: &str| {
        NaiveDate::parse_from_str(s, format)
            .ok()
            .filter(|d| (1..=9999).contains(&d.year()))
            .ok_or(WRONG_TIME)
    };
    let start_day = date(text("Start Date"), "%Y/%m/%d")?;
    let end_known = !text("End Date").is_empty();
    let end_day = if end_known {
        date(text("End Date"), "%Y/%m/%d")?
    } else {
        date(&suggestion.end_date, "%Y-%m-%d")?
    };
    let clock = |key: &str, default: &str| {
        let v = text(key);
        if v.is_empty() {
            default.to_string()
        } else {
            v.to_string()
        }
    };
    let start_clock = clock("Start Time(24hr)", &suggestion.start_time);
    let end_clock = clock("End Time(24hr)", &suggestion.end_time);
    let start = start_day
        .and_time(NaiveTime::parse_from_str(&start_clock, "%H:%M").map_err(|_| WRONG_TIME)?);
    let end =
        end_day.and_time(NaiveTime::parse_from_str(&end_clock, "%H:%M").map_err(|_| WRONG_TIME)?);
    if end <= start || (!end_known && (end_day - start_day).num_days() > 1) {
        return Err(WRONG_TIME);
    }
    let reason = suggestion.reason.trim_matches(space);
    if reason.is_empty() {
        return Err("AI 暫排缺少估算理由。");
    }
    let missing = [
        ("Start Time(24hr)", "開始時間"),
        ("End Date", "結束日期"),
        ("End Time(24hr)", "結束時間"),
    ]
    .into_iter()
    .filter_map(|(k, v)| text(k).is_empty().then_some(v))
    .collect::<Vec<_>>()
    .join("、");
    let desc = format!(
        "AI 暫排（非公文明訂時間）\n待確認欄位：{missing}\n暫排時段（台北時間）：{}–{}\n估算理由：{reason}\n匯入後請至 EIP 行事曆核對並修改實際起訖時間。\n\n{}",
        start.format("%Y/%m/%d %H:%M"),
        end.format("%Y/%m/%d %H:%M"),
        text("Description")
    );
    row["Start Time"] = json!(start.format("%H:%M:00").to_string());
    row["Start Time(24hr)"] = json!(start_clock);
    row["End Date"] = json!(end.format("%Y/%m/%d").to_string());
    row["End Time"] = json!(end.format("%H:%M:00").to_string());
    row["End Time(24hr)"] = json!(end_clock);
    row["Work Hour"] = json!(six_significant((end - start).num_seconds() as f64 / 3600.));
    row["All day event"] = json!("假");
    row["Description"] = json!(desc);
    Ok(row)
}

pub(crate) fn tracking_supports(
    candidate: &str,
    date: &str,
    anchor: &str,
    offset: &str,
    original: &str,
    evidence: &str,
) -> bool {
    if candidate != date || evidence.trim_matches(space).is_empty() {
        return false;
    }
    let Some(computed) = parse_date(anchor)
        .ok()
        .and_then(|d| d.checked_add_days(Days::new(offset.parse().ok()?)))
    else {
        return false;
    };
    if !(1..=9999).contains(&computed.year()) || computed.to_string() != candidate {
        return false;
    }
    let (a, b) = (normalized(original), normalized(evidence));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a.contains(&b) || b.contains(&a) {
        return true;
    }
    if a.chars().count() > 8000 || b.chars().count() > 8000 {
        return false;
    }
    let a: Vec<_> = a.chars().collect();
    let grams: std::collections::HashSet<_> = a.windows(4).collect();
    b.chars()
        .collect::<Vec<_>>()
        .windows(4)
        .any(|word| grams.contains(word))
}
