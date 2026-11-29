//! Project owner-enabled follow-up work and user-selected reminders from approved source rows.
use crate::dates::{parse_date, space};
use chrono::{Datelike, Days, NaiveDate};
use fancy_regex::Regex;
use pyo3::{
    exceptions::{PyOverflowError, PyValueError},
    prelude::*,
};
use serde_json::Value;

use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};
use unicode_normalization::UnicodeNormalization;

const TRACK_REASON: &str = "AI 追蹤提醒的天數或理由格式無效。";
const TRACK_RANGE: &str = "AI 追蹤提醒超出可表示的日期範圍。";
static PERIOD: LazyLock<Regex> = LazyLock::new(|| {
    crate::dates::pattern(
        r"(?:文到|函到|收文|送達|收到(?:本函|本公文)?|收受(?:本函|本公文)?|接獲本函|發文|發函|函發)",
    )
});

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn decode(s: &str) -> PyResult<Value> {
    serde_json::from_str(s).map_err(|e| PyValueError::new_err(e.to_string()))
}
fn trim(s: &str) -> &str {
    s.trim_matches(space)
}
fn date(s: &str) -> PyResult<NaiveDate> {
    parse_date(s).map_err(PyValueError::new_err)
}
fn supported(d: NaiveDate) -> bool {
    (1..=9999).contains(&d.year())
}
fn days_later(raw: &str, offset: &str) -> Option<String> {
    let day = parse_date(raw)
        .ok()?
        .checked_add_days(Days::new(offset.parse().ok()?))?;
    supported(day).then(|| day.to_string())
}
#[pyfunction]
fn reminder_opt_in(owner: &str, identity: &str, configured: &str) -> bool {
    crate::tracking_enabled(owner, identity, configured)
}
#[pyfunction]
fn tracking_reason(reason: &str) -> PyResult<&str> {
    let s = trim(reason);
    if s.is_empty() || s.chars().any(|c| c < ' ') {
        return Err(PyValueError::new_err(TRACK_REASON));
    }
    Ok(s)
}
#[pyfunction]
fn tracking_allowed_text(quote: &str, has_date: bool) -> PyResult<bool> {
    if trim(quote).is_empty() {
        return Err(PyValueError::new_err("AI 追蹤提醒缺少可確認的工作原文。"));
    }
    if has_date {
        return Ok(false);
    }
    // The original unspecified-date guard keeps OCR whitespace for this particular check.
    Ok(!PERIOD
        .is_match(&quote.nfkc().collect::<String>())
        .map_err(|e| PyValueError::new_err(e.to_string()))?)
}
#[pyfunction]
#[pyo3(signature=(issued,days,receipt=None))]
fn tracking_date(
    issued: &str,
    days: &str,
    receipt: Option<&str>,
) -> PyResult<(String, String, String)> {
    let (anchor, source) = receipt.filter(|s| !s.is_empty()).map_or(
        (issued, "公文發文日期（收文日未確認）"),
        |d| (d, "EIP 收文日期"),
    );
    let deadline = days_later(anchor, days).ok_or_else(|| PyValueError::new_err(TRACK_RANGE))?;
    Ok((anchor.into(), source.into(), deadline))
}
#[pyfunction]
fn tracking_supports(
    py: Python<'_>,
    candidate: &str,
    date: &str,
    anchor: &str,
    offset: &str,
    original: &str,
    evidence: &str,
) -> bool {
    py.allow_threads(|| {
        super::dates::tracking_supports(candidate, date, anchor, offset, original, evidence)
    })
}
#[pyfunction]
fn preparation_anchor(row: &str) -> PyResult<Vec<String>> {
    let row = decode(row)?;
    Ok([
        "Custom Field1",
        "Subject",
        "Start Date",
        "Start Time(24hr)",
        "End Date",
        "End Time(24hr)",
    ]
    .iter()
    .map(|k| text(&row, k).to_string())
    .collect())
}

#[pyfunction]
fn preparation_earliest(today: &str, issued: &str) -> PyResult<String> {
    Ok(date(today)?.max(date(issued)?).to_string())
}
#[pyfunction]
fn preparation_projection(
    base: &str,
    proposal: &str,
    project: &str,
    earliest: &str,
) -> PyResult<String> {
    crate::preparation::projection(&decode(base)?, &decode(proposal)?, project, earliest)
        .map(|v| v.to_string())
        .map_err(PyValueError::new_err)
}

#[pyfunction]
fn user_reminder_rows(
    rows: &str,
    ops: Vec<(String, String, i32, bool)>,
    selected: HashMap<usize, i64>,
    preview: bool,
) -> PyResult<String> {
    let data = decode(rows)?;
    let base = data
        .as_array()
        .ok_or_else(|| PyValueError::new_err("需要可核對的行事曆列。"))?;
    crate::reminder_rows::transform(base, ops, selected, preview)
        .map(|v| v.to_string())
        .map_err(|e| {
            if e.to_string() == "date value out of range" {
                PyOverflowError::new_err(e.to_string())
            } else {
                PyValueError::new_err(e.to_string())
            }
        })
}

#[pyfunction]
fn tracking_candidate(status: &str, basis: &str, suggested: bool, timed: bool) -> bool {
    status == "current" && basis == "unspecified" && suggested && !timed
}
#[pyfunction]
fn reminder_options(dates: Vec<String>) -> Vec<String> {
    dates.iter().map(|s| trim(s).to_owned()).collect()
}
#[pyfunction]
fn unresolved_reminder(
    count: usize,
    states: Vec<(String, String, usize, String)>,
    selected: HashSet<usize>,
) -> Option<usize> {
    if count < 2 {
        return None;
    }
    states
        .iter()
        .enumerate()
        .find_map(|(i, (op, target, n, note))| {
            (*n == 0
                && !note.is_empty()
                && op == "add_relative_reminder"
                && target == "single_verified_deadline"
                && !selected.contains(&i))
            .then_some(i)
        })
}
#[pyfunction]
fn checked_preparations(
    response: &str,
    refs: &str,
    resolve: &Bound<'_, PyAny>,
) -> PyResult<Vec<usize>> {
    let value = decode(response)?;
    let entries = decode(refs)?;
    let expected = entries
        .as_array()
        .ok_or_else(|| PyValueError::new_err("準備提醒核對結果不完整。"))?;
    let checks = value["checks"]
        .as_array()
        .filter(|c| c.len() == expected.len())
        .ok_or_else(|| PyValueError::new_err("準備提醒核對結果不完整。"))?;
    let mut by_index = vec![None; expected.len()];
    for check in checks {
        let i = check["index"]
            .as_u64()
            .and_then(|i| usize::try_from(i).ok())
            .filter(|&i| i < expected.len() && by_index[i].is_none())
            .ok_or_else(|| PyValueError::new_err("準備提醒核對索引無效。"))?;
        let decision = text(check, "decision");
        if !matches!(decision, "keep" | "reject") || trim(text(check, "reason")).is_empty() {
            return Err(PyValueError::new_err("準備提醒核對結果無效。"));
        }
        let cited: Vec<(String, i64, i64)> = resolve
            .call1((check["evidence_spans"].to_string(),))?
            .extract()?;
        let originals = expected[i]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if !cited.iter().any(|(sid, start, end)| {
            originals.iter().any(|r| {
                text(r, "source_id") == sid
                    && r["end_line"].as_i64().is_some_and(|n| *start <= n)
                    && r["start_line"].as_i64().is_some_and(|n| *end >= n)
            })
        }) {
            return Err(PyValueError::new_err("準備提醒核對未引用該事項的來源。"));
        }
        by_index[i] = Some(decision == "keep");
    }
    Ok(by_index
        .iter()
        .enumerate()
        .filter_map(|(i, &keep)| (keep == Some(true)).then_some(i))
        .collect())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(preparation_earliest, m)?)?;
    m.add_function(wrap_pyfunction!(tracking_candidate, m)?)?;
    m.add_function(wrap_pyfunction!(reminder_options, m)?)?;
    m.add_function(wrap_pyfunction!(unresolved_reminder, m)?)?;
    m.add_function(wrap_pyfunction!(checked_preparations, m)?)?;
    m.add_function(wrap_pyfunction!(reminder_opt_in, m)?)?;
    m.add_function(wrap_pyfunction!(tracking_reason, m)?)?;
    m.add_function(wrap_pyfunction!(tracking_allowed_text, m)?)?;
    m.add_function(wrap_pyfunction!(tracking_date, m)?)?;
    m.add_function(wrap_pyfunction!(tracking_supports, m)?)?;
    m.add_function(wrap_pyfunction!(preparation_anchor, m)?)?;
    m.add_function(wrap_pyfunction!(preparation_projection, m)?)?;
    m.add_function(wrap_pyfunction!(user_reminder_rows, m)?)?;
    crate::reminder_assignment::register(m)
}
