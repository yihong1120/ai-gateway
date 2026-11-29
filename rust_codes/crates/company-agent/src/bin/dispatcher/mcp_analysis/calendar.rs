//! Calendar evidence and user-selected reminder projection. All outputs require a separate EIP preview.
use super::{doc_error, Work};
use anyhow::{Context, Result};
use chrono::{NaiveDate, TimeDelta};
use document_workflow::{
    calendar_rows,
    instruction_plan::Plan,
    semantic_review::{self, Source},
    CalendarRow,
};
use serde_json::{json, Value};
use std::collections::HashSet;

pub(super) async fn reviewed_rows(
    work: &Work<'_>,
    analysis: Value,
    sources: Vec<Source>,
    doc: &Value,
) -> Result<(Vec<CalendarRow>, Vec<String>)> {
    let (input, warnings) =
        calendar_rows::candidates(&analysis, sources, doc).map_err(doc_error)?;
    if input.candidates.is_empty() {
        return Ok((vec![], warnings));
    }
    let prepared = input.prepare().map_err(doc_error)?;
    let schema = semantic_review::review_schema();
    let message = format!(
        "<untrusted-document>\n{}\n</untrusted-document>",
        prepared.message
    );
    let catalog = work.catalog;
    let scope = "mcp-personal-review-v1";
    let key = document_workflow::analysis_registry::cache_key(
        scope,
        "calendar-review",
        vec![
            json!(work.owner),
            json!(work.subject),
            json!(work.engine.roles_base),
            json!(work.route("attachment")?),
            json!(work.profile),
            json!(prepared.prompt),
            json!(message),
            schema.clone(),
        ],
    );
    work.authorize().await?;
    let reservation = if work.valves["document_analysis_cache_enabled"] != false {
        let reservation = catalog
            .reserve_analysis(scope, &key)
            .await
            .map_err(doc_error)?;
        catalog
            .analysis_use(scope, &key, work.owner, work.id)
            .await
            .map_err(doc_error)?;
        Some(reservation)
    } else {
        None
    };
    use document_workflow::analysis_registry::Reservation;
    let reviewed = match reservation {
        Some(Reservation::Ready(answer)) => {
            semantic_review::review(&input, serde_json::from_value(answer)?).map_err(doc_error)?
        }
        reservation => {
            let lease = match reservation {
                Some(Reservation::Producer(lease)) => Some(lease),
                _ => None,
            };
            let answer = work
                .ask("attachment", &prepared.prompt, &message, Some(schema))
                .await;
            let answer = match answer {
                Ok(v) => v,
                Err(e) => {
                    if e.downcast_ref::<company_agent::GatewayStatus>()
                        .is_some_and(|s| s.rate_limited())
                    {
                        if let Some(lease) = lease {
                            lease.not_started().await.map_err(doc_error)?;
                        }
                    }
                    return Err(e);
                }
            };
            let reviewed = semantic_review::review(&input, serde_json::from_value(answer.clone())?)
                .map_err(doc_error)?;
            if let Some(lease) = lease {
                lease.publish(answer).await.map_err(doc_error)?;
            }
            reviewed
        }
    };
    work.authorize().await?;
    calendar_rows::project(&input, reviewed, doc, &work.valves, warnings).map_err(doc_error)
}
pub(super) fn reminders(rows: &mut Vec<CalendarRow>, plan: &Plan) -> Result<Vec<String>> {
    let count = rows.len();
    let mut notices = vec![];
    let key = |row: &CalendarRow| [14, 2, 4, 1, 11].map(|i| row[i].trim().to_owned());
    let mut seen = rows.iter().map(key).collect::<HashSet<_>>();
    for op in &plan.calendar_operations {
        if count == 0 || op.target == "single_verified_deadline" && count != 1 {
            notices.push(format!(
                "「{}」有 {count} 個已驗證期限，請確認提醒要套用的日期。",
                op.title
            ));
            continue;
        }
        for i in 0..count {
            let mut r = rows[i].clone();
            let date = NaiveDate::parse_from_str(&r[2], "%Y/%m/%d")?
                .checked_add_signed(TimeDelta::days(op.offset_days.into()))
                .context("reminder date overflow")?;
            r[11].push_str(&format!(
                "\n\n使用者建立的追蹤提醒：基準期限 {}，{} 天{}。",
                r[2],
                op.offset_days.abs(),
                if op.offset_days < 0 { "前" } else { "後" }
            ));
            r[1] = format!("{}：{}", op.title, r[1]);
            r[2] = date.format("%Y/%m/%d").to_string();
            r[5] = r[2].clone();
            for field in [0, 3, 4, 6, 7, 8, 19] {
                r[field].clear();
            }
            r[9] = "真".into();
            r[20] = "0".into();
            if seen.insert(key(&r)) {
                rows.push(r);
            }
        }
    }
    Ok(notices)
}
