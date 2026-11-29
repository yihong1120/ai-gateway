//! Retain only source-backed assignees and compatible reviewed calendar groupings.
use pyo3::{exceptions::PyValueError, prelude::*};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::LazyLock;

#[pyfunction]
#[pyo3(signature=(basis,executor,responsible))]
fn check_assignment(
    basis: &str,
    executor: Option<&str>,
    responsible: Option<&str>,
) -> PyResult<()> {
    if !matches!(basis, "explicit" | "relative" | "unspecified") {
        return Err(PyValueError::new_err("行程 1 的來源關係格式無效。"));
    }
    if executor != responsible {
        return Err(PyValueError::new_err(
            "行程 1 的辦理責任與來源關係不一致，請核對。",
        ));
    }
    Ok(())
}

#[pyfunction]
#[pyo3(signature=(basis,anchor,anchor_verified,supplied,end,verified,dates,compact))]
fn assignment_changes(
    basis: &str,
    anchor: bool,
    anchor_verified: bool,
    supplied: Option<&str>,
    end: Option<&str>,
    verified: bool,
    dates: Vec<String>,
    compact: &str,
) -> PyResult<String> {
    static CALENDAR_DAY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d{1,4}[年/月.\-]\d{1,2}").unwrap());
    if basis == "relative" && anchor && !anchor_verified {
        return Err(PyValueError::new_err(
            "行程 1 的起算日期缺少逐字來源，請核對。",
        ));
    }
    let usable = match basis {
        "explicit" => supplied.is_some_and(|s| !s.is_empty()) && CALENDAR_DAY.is_match(compact),
        "relative" => anchor,
        _ => false,
    };
    let mut patch = json!({});
    if !usable {
        patch = json!({"status":"needs_review","start_date":null,"start_time":null,"end_date":null,"end_time":null});
    } else if basis == "explicit" && !verified && dates.len() == 1 {
        patch["start_date"] = json!(dates[0]);
        if end == supplied {
            patch["end_date"] = json!(dates[0]);
        }
    }
    Ok(patch.to_string())
}

#[derive(Deserialize)]
struct Merge {
    index: usize,
    decision: String,
    target: Option<usize>,
}

fn decode<T: serde::de::DeserializeOwned>(value: &str) -> PyResult<T> {
    serde_json::from_str(value).map_err(|e| PyValueError::new_err(e.to_string()))
}

fn range(span: &Value) -> PyResult<(&str, i64, i64)> {
    let error = || PyValueError::new_err("行程欄位缺少有效的來源行號。");
    Ok((
        span["source_id"].as_str().ok_or_else(error)?,
        span["start_line"].as_i64().ok_or_else(error)?,
        span["end_line"].as_i64().ok_or_else(error)?,
    ))
}
fn merge_spans(mut spans: Vec<Value>) -> PyResult<Value> {
    for span in &spans {
        range(span)?;
    }
    spans.sort_by(|a, b| range(a).unwrap().cmp(&range(b).unwrap()));
    let mut merged: Vec<Value> = Vec::new();
    for span in spans {
        let (sid, start, end) = range(&span)?;
        if let Some(last) = merged.last_mut()
            && let (prev, _, last_end) = range(last)?
            && prev == sid
            && start <= last_end.saturating_add(1)
        {
            last["end_line"] = json!(end.max(last_end));
        } else {
            merged.push(span)
        }
    }
    Ok(Value::Array(merged))
}

#[pyfunction]
fn reviewed_calendar_groups(events: &str, checks: &str) -> PyResult<String> {
    let mut events: Vec<Value> = decode(events)?;
    let checks: Vec<Merge> = decode(checks)?;
    let index_error = || PyValueError::new_err("行程合併對應無效，未自動匯入。");
    for check in checks.iter().filter(|c| c.decision == "merge") {
        let source = events.get(check.index).ok_or_else(index_error)?.clone();
        let target = events
            .get_mut(check.target.ok_or_else(index_error)?)
            .ok_or_else(index_error)?;
        if source["tracking"] != target["tracking"] {
            return Err(PyValueError::new_err(
                "追蹤提醒與原文明定行程不可合併，請核對。",
            ));
        }
        if [
            "project_name",
            "start_date",
            "start_time",
            "end_date",
            "end_time",
        ]
        .iter()
        .any(|k| source[*k] != target[*k])
        {
            return Err(PyValueError::new_err(
                "合併行程的工程或起訖不一致，請核對；未自動匯入。",
            ));
        }
        let spans = [&source["description_spans"], &target["description_spans"]]
            .into_iter()
            .flat_map(|v| v.as_array().into_iter().flatten().cloned())
            .collect();
        target["description_spans"] = merge_spans(spans)?;
        if let Some(extra) = source["preparation_reminders"]
            .as_array()
            .filter(|s| !s.is_empty())
        {
            let mut combined = target["preparation_reminders"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            combined.extend_from_slice(extra);
            target["preparation_reminders"] = Value::Array(combined);
        }
    }
    let mut output = Vec::new();
    for check in checks.into_iter().filter(|c| c.decision == "keep") {
        let event = events.get(check.index).ok_or_else(index_error)?;
        let mut changes = json!({});
        for key in ["description_spans", "preparation_reminders"] {
            if let Some(v) = event.get(key) {
                changes[key] = v.clone();
            }
        }
        output.push((check.index, changes));
    }
    Ok(json!(output).to_string())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(check_assignment, m)?)?;
    m.add_function(wrap_pyfunction!(assignment_changes, m)?)?;
    m.add_function(wrap_pyfunction!(reviewed_calendar_groups, m)?)?;
    Ok(())
}
