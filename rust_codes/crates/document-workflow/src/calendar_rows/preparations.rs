//! A preparation reminder must cite an approved event and pass its own source review.
use super::{compact, row, text};
use crate::{
    CalendarRow, HEADERS, Result, dates,
    group_analysis::AUTOMATIC_PROMPTS,
    invalid,
    semantic_review::{Decision, Input, Prepared, Review, Span},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

struct Entry {
    candidate: usize,
    suggestion: Value,
    evidence: Vec<Span>,
    neutral_event: Value,
}
pub(super) struct Proposals(Vec<Entry>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    checks: Vec<Check>,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Keep,
    Reject,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    index: usize,
    decision: Verdict,
    reason: String,
    evidence_spans: Vec<Span>,
}

impl Proposals {
    pub(super) fn new(input: &Input, message: &Value, reviewed: &Review) -> Result<Self> {
        let mut entries = vec![];
        for check in reviewed
            .checks
            .iter()
            .filter(|check| check.decision == Decision::Keep)
        {
            let candidate = &input.candidates[check.index];
            let mut neutral_event = message["events"][check.index].clone();
            let Some(raw) = neutral_event
                .as_object_mut()
                .ok_or_else(|| invalid("無效的行程。"))?
                .remove("preparation_reminders")
            else {
                continue;
            };
            if candidate.tracking.is_some()
                || candidate.relative.as_ref().is_some_and(|proof| {
                    proof["anchor"] == "receipt" && text(proof, "anchor_source").contains("暫代")
                })
            {
                continue;
            }
            for suggestion in raw
                .as_array()
                .ok_or_else(|| invalid("準備提醒資料無效。"))?
            {
                let evidence: Vec<Span> =
                    serde_json::from_value(suggestion["evidence_spans"].clone())?;
                input.quote(&evidence)?;
                if ["action", "reason"].iter().any(|k| {
                    text(suggestion, k).trim().is_empty()
                        || text(suggestion, k).chars().any(char::is_control)
                }) || suggestion["days_before"]
                    .as_u64()
                    .is_none_or(|days| days == 0)
                {
                    return Err(invalid("準備提醒的內容或天數無效。"));
                }
                entries.push(Entry {
                    candidate: check.index,
                    neutral_event: neutral_event.clone(),
                    suggestion: suggestion.clone(),
                    evidence,
                });
            }
        }
        Ok(Self(entries))
    }
    pub(super) fn len(&self) -> usize {
        self.0.len()
    }
    pub(super) fn prepare(&self, message: &Value) -> Option<Prepared> {
        if self.0.is_empty() {
            return None;
        }
        let suggestions=self.0.iter().enumerate().map(|(index,e)| json!({"index":index,"event":e.neutral_event,"suggestion":e.suggestion})).collect::<Vec<_>>();
        Some(Prepared {
            prompt: AUTOMATIC_PROMPTS["preparation_prompt"]
                .as_str()
                .expect("bundled reviewer prompt")
                .into(),
            message: json!({"sources":message["sources"],"suggestions":suggestions}),
        })
    }
    pub(super) fn validate(&self, input: &Input, value: &Value) -> Result<Vec<usize>> {
        let mut checks = serde_json::from_value::<Reply>(value.clone())?.checks;
        if checks.len() != self.0.len() {
            return Err(invalid("準備提醒核對結果不完整。"));
        }
        checks.sort_by_key(|c| c.index);
        let mut kept = vec![];
        for (i, check) in checks.into_iter().enumerate() {
            if check.index != i || check.reason.trim().is_empty() {
                return Err(invalid("準備提醒索引或理由無效。"));
            }
            input.quote(&check.evidence_spans)?;
            if !check.evidence_spans.iter().any(|v| {
                self.0[i].evidence.iter().any(|s| {
                    v.source_id == s.source_id
                        && v.end_line >= s.start_line
                        && v.start_line <= s.end_line
                })
            }) {
                return Err(invalid("事前準備核對未引用該項來源。"));
            }
            if matches!(check.decision, Verdict::Keep) {
                kept.push(i);
            }
        }
        Ok(kept)
    }
    pub(super) fn rows(
        &self,
        kept: &[usize],
        input: &Input,
        doc: &Value,
        valves: &Value,
        today: &str,
    ) -> Result<(Vec<CalendarRow>, Vec<String>)> {
        let earliest = dates::parse_date(today)
            .map_err(invalid)?
            .max(
                dates::parse_date(&text(&doc["issued"], "gregorian").replace('/', "-"))
                    .map_err(invalid)?,
            )
            .to_string();
        let mut seen = HashSet::new();
        let mut added = vec![];
        let mut notices = vec![];
        for &i in kept {
            let e = &self.0[i];
            let candidate = &input.candidates[e.candidate];
            let base = row(candidate, doc, input, valves)?;
            let project = candidate
                .event
                .get("project_name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let base_json = Value::Object(
                HEADERS
                    .iter()
                    .zip(&base)
                    .map(|(k, v)| (k.to_string(), json!(v)))
                    .collect(),
            );
            let mut suggestion = e.suggestion.clone();
            suggestion["days_before"] = json!(suggestion["days_before"].to_string());
            let projected =
                crate::preparation::projection(&base_json, &suggestion, project, &earliest)
                    .map_err(invalid)?;
            if let Some(notice) = projected["notice"].as_str() {
                if !notices.iter().any(|n| n == notice) {
                    notices.push(notice.to_owned());
                }
                continue;
            }
            let dedup_key = (
                base[2].clone(),
                base[4].clone(),
                if project.is_empty() {
                    base[14].clone()
                } else {
                    project.to_owned()
                },
                text(&projected, "scheduled").to_owned(),
                compact(text(&suggestion, "action")),
            );
            if seen.insert(dedup_key) {
                added.push(std::array::from_fn(|j| {
                    projected["changes"][HEADERS[j]]
                        .as_str()
                        .map_or_else(|| base[j].clone(), str::to_owned)
                }));
            }
        }
        Ok((added, notices))
    }
}
