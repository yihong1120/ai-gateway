//! Plan reviews over complete authenticated calendar snapshots and verify each response index.
use crate::calendar_evidence::Event;
#[cfg(feature = "python")]
use pyo3::{exceptions::PyValueError, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};
#[cfg(feature = "python")]
use std::collections::BTreeMap;

const INVALID: &str = "行程來源資料不完整，未新增。";
const TOO_MANY: &str = "AI 行程核對候選過多，未新增；請分批處理。";
const TOO_LARGE: &str = "AI 行程核對原文超出範圍，未新增；未截斷內容猜測。";
const TOO_MANY_BATCHES: &str = "AI 行程核對批次過多，未新增；請分批處理。";
#[cfg(feature = "python")]
const BAD_RESPONSE: &str = "AI 行程核對回應漏項或重複，未自動新增。";

#[derive(Deserialize)]
struct Snapshot<'a> {
    #[serde(borrow)]
    incoming: &'a RawValue,
    #[serde(borrow)]
    candidates: Vec<Candidate<'a>>,
}
#[derive(Deserialize)]
struct Candidate<'a> {
    event_id: String,
    #[serde(default)]
    shared: bool,
    #[serde(borrow)]
    event: &'a RawValue,
}
#[derive(Serialize, Default)]
pub(crate) struct Plan {
    pub(crate) manual: Vec<(usize, Value)>,
    pub(crate) cached: Vec<usize>,
    pub(crate) pending: Vec<(usize, String)>,
    pub(crate) chunks: Vec<Vec<usize>>,
}
struct Item {
    advanced: bool,
    candidates: usize,
    characters: usize,
}

fn manual_result(
    incoming: &Event,
    candidates: &[Candidate<'_>],
    events: &[Event],
) -> Option<Value> {
    let manual: Vec<_> = candidates
        .iter()
        .zip(events)
        .filter(|(_, e)| incoming.manual_preferred(e))
        .collect();
    let (chosen, existing) = manual
        .iter()
        .min_by_key(|(c, _)| (!c.shared, &c.event_id))?;
    if manual.iter().enumerate().any(|(i, (_, a))| {
        manual[i + 1..]
            .iter()
            .any(|(_, b)| !a.compatible(b) || !a.clock_compatible(b))
    }) {
        return Some(
            json!({"status":"conflict","reason":"多筆手動行程的時間或責任人不同，無法唯一確認；請人工核對，未新增。"}),
        );
    }
    Some(json!({
        "status":"existing","receipt":{"event_id":chosen.event_id,"detail_verified":true},
        "reason":"原文、具體工作與日期一致，優先沿用既有手動行程；未新增或修改時間與附件。",
        "ai_review":{"method":"source_evidence","decision":"existing","manual_preferred":true,
            "manual_time_override":!incoming.clock_compatible(existing),"shared_event":chosen.shared,
            "existing_matches":manual.len(),"schedule_revision":false,"reasons":["相同完整原文與工作，保留既有人工排程。"]}
    }))
}

fn fingerprint(raw: &str, revision_days: u32) -> String {
    let mut hash = Sha256::new();
    hash.update(format!(r#"["shared-revisions-v4", {revision_days}, "#));
    hash.update(raw);
    hash.update("]");
    format!("{:x}", hash.finalize())
}
fn advanced(a: &Event, b: &Event) -> bool {
    a.custom_fields != b.custom_fields
        || a.start_date != b.start_date
        || a.end_date != b.end_date
        || a.all_day != b.all_day
        || a.start_time != b.start_time
        || a.end_time != b.end_time
}
fn item(index: usize, snapshot: &Snapshot<'_>, incoming: &Event, events: &[Event]) -> Item {
    // Match Python's ensure_ascii=False, default separators, and Unicode code-point len exactly.
    // Raw subtrees retain every unknown field, number, escaped control and quoted string.
    let mut characters = r#"{"index": , "incoming": , "candidates": []}"#.len()
        + index.to_string().len()
        + snapshot.incoming.get().chars().count();
    for (n, candidate) in snapshot.candidates.iter().enumerate() {
        characters += usize::from(n != 0) * 2
            + r#"{"candidate_index": , "event": }"#.len()
            + n.to_string().len()
            + candidate.event.get().chars().count();
    }
    Item {
        advanced: events.iter().any(|e| advanced(incoming, e)),
        candidates: events.len(),
        characters,
    }
}
fn chunks(items: &[Item]) -> Result<Vec<Vec<usize>>, &'static str> {
    let mut chunks = vec![];
    let mut chunk = vec![];
    let (mut advanced, mut candidates, mut length) = (false, 0, 0);
    let base = r#"{"events": []}"#.len();
    for (index, item) in items.iter().enumerate() {
        if base + item.characters > 120_000 {
            return Err(TOO_LARGE);
        }
        if !chunk.is_empty()
            && (chunk.len() + 1 > if advanced || item.advanced { 2 } else { 4 }
                || candidates + item.candidates > 32
                || base + length + 2 + item.characters > 120_000)
        {
            chunks.push(std::mem::take(&mut chunk));
            (advanced, candidates, length) = (false, 0, 0);
        }
        length += usize::from(!chunk.is_empty()) * 2 + item.characters;
        candidates += item.candidates;
        advanced |= item.advanced;
        chunk.push(index);
    }
    if !chunk.is_empty() {
        chunks.push(chunk);
    }
    if chunks.len() > 16 {
        Err(TOO_MANY_BATCHES)
    } else {
        Ok(chunks)
    }
}

pub(crate) fn plan(
    rows: Vec<(usize, String, Option<String>)>,
    reviewer: bool,
    revision_days: u32,
) -> Result<Plan, &'static str> {
    let mut plan = Plan::default();
    let mut items = vec![];
    let mut total = 0;
    for (slot, raw, cache) in rows {
        let ctx: Snapshot = serde_json::from_str(&raw).map_err(|_| INVALID)?;
        let parse = |v: &RawValue| serde_json::from_str::<Event>(v.get()).map_err(|_| INVALID);
        let incoming = parse(ctx.incoming)?;
        let events = ctx
            .candidates
            .iter()
            .map(|c| parse(c.event))
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(result) = manual_result(&incoming, &ctx.candidates, &events) {
            plan.manual.push((slot, result));
        } else if reviewer {
            let digest = fingerprint(&raw, revision_days);
            if cache.as_deref() == Some(&digest) {
                plan.cached.push(slot);
                continue;
            }
            total += events.len();
            if events.len() > 32 || total > 128 {
                return Err(TOO_MANY);
            }
            items.push(item(plan.pending.len(), &ctx, &incoming, &events));
            plan.pending.push((slot, digest));
        }
    }
    plan.chunks = chunks(&items)?;
    Ok(plan)
}

#[cfg(feature = "python")]
#[pyfunction]
pub fn plan_calendar_reviews(
    py: Python<'_>,
    rows: Vec<(usize, String, Option<String>)>,
    reviewer: bool,
    revision_days: u32,
) -> PyResult<String> {
    py.allow_threads(|| {
        let plan = plan(rows, reviewer, revision_days).map_err(PyValueError::new_err)?;
        serde_json::to_string(&plan).map_err(|_| PyValueError::new_err(INVALID))
    })
}

#[cfg(feature = "python")]
#[pyfunction]
pub fn calendar_review_order(expected: Vec<usize>, actual: Vec<String>) -> PyResult<Vec<usize>> {
    let positions: BTreeMap<_, _> = actual
        .iter()
        .enumerate()
        .map(|(i, n)| {
            n.parse::<usize>()
                .map(|n| (n, i))
                .map_err(|_| PyValueError::new_err(BAD_RESPONSE))
        })
        .collect::<PyResult<_>>()?;
    if positions.len() != actual.len() || positions.len() != expected.len() {
        return Err(PyValueError::new_err(BAD_RESPONSE));
    }
    expected
        .into_iter()
        .map(|n| {
            positions
                .get(&n)
                .copied()
                .ok_or_else(|| PyValueError::new_err(BAD_RESPONSE))
        })
        .collect()
}
