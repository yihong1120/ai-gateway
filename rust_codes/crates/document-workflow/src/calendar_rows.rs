//! Ground candidate calendar rows in authorised source text and obtain an independent semantic review.
use crate::{
    CalendarRow, Result,
    analysis_registry::{Reservation, cache_key},
    catalog::OutputCatalog,
    dates, group_analysis, invalid,
    semantic_review::{self, Candidate, Decision, Input, Review, Source, Span},
    source_clocks::{CLOCK, RANGE},
};
use chrono::NaiveDate;
use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn compact(s: &str) -> String {
    s.nfkc().filter(|c| !c.is_whitespace()).collect()
}
fn spans(event: &Value, field: &str) -> Result<Vec<Span>> {
    Ok(serde_json::from_value(
        event["evidence_spans"][field].clone(),
    )?)
}
fn evidence(input: &Input, event: &Value, field: &str) -> Result<String> {
    input.quote(&spans(event, field)?)
}
fn overnight(input: &Input, event: &Value, refs: &[Span]) -> Result<bool> {
    static TIMES: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(&format!(
            "(?P<start>{CLOCK}){RANGE}(?:翌日|次日|隔日)(?P<end>{CLOCK})"
        ))
        .unwrap()
    });
    let start = text(event, "start_date");
    let end = text(event, "end_date");
    if NaiveDate::parse_from_str(start, "%Y-%m-%d")?.succ_opt()
        != Some(NaiveDate::parse_from_str(end, "%Y-%m-%d")?)
    {
        return Ok(false);
    }
    for span in refs {
        let span = std::slice::from_ref(span);
        if !input.verifies_date(start, span)? {
            continue;
        }
        let quote = compact(&input.quote(span)?);
        for pair in TIMES.captures_iter(&quote) {
            if crate::source_clocks::clock_in(&pair["start"], text(event, "start_time"))?
                && crate::source_clocks::clock_in(&pair["end"], text(event, "end_time"))?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
mod estimates;
mod preparations;
#[cfg(test)]
mod tests;
use estimates::DatePolicy;

fn candidate(
    input: &Input,
    raw: Value,
    doc: &Value,
    policy: Option<&DatePolicy>,
) -> Result<Candidate> {
    if policy.is_some()
        && !raw["assignment"].is_null()
        && raw["assignment"]["executor"] != raw["responsible_party"]
    {
        return Err(invalid("行程的辦理責任與交辦關係不一致。"));
    }
    let mut event = input.optional_fields(raw)?;
    let action = evidence(input, &event, "action")?;
    let _ = evidence(input, &event, "relevance")?;
    let _ = evidence(input, &event, "title")?;
    if text(&event, "action").is_empty() || text(&event, "action").chars().count() > 120 {
        return Err(invalid("invalid action"));
    }
    let tracking = if let Some(policy) = policy {
        policy.tracking(&mut event, &action)?
    } else {
        None
    };
    let mut relative = None;
    if event["assignment"]["date_basis"] == "relative" {
        let spec = &event["assignment"]["relative_deadline"];
        let refs = if spans(&event, "start_date")?.is_empty() {
            spans(&event, "action")?
        } else {
            spans(&event, "start_date")?
        };
        let quote = input.quote(&refs)?;
        let issued = text(&doc["issued"], "gregorian").replace('/', "-");
        let mut proof = dates::estimate(
            &quote,
            &serde_json::from_value(spec.clone())?,
            &event["start_date"],
            &event["end_date"],
            &issued,
            policy.and_then(|p| {
                p.receipt.as_deref().map(|day| {
                    (
                        day,
                        text(doc, "reference_number"),
                        text(doc, "reference_number"),
                        p.today.as_str(),
                    )
                })
            }),
        )
        .map_err(invalid)?;
        for (k, v) in spec.as_object().ok_or_else(|| invalid("invalid period"))? {
            proof[k] = v.clone();
        }
        event["start_date"] = proof["deadline"].clone();
        if !event["end_date"].is_null() {
            event["end_date"] = proof["deadline"].clone();
        }
        event["assignment"]["anchor_date"] = proof["anchor_date"].clone();
        event["tentative_schedule"] = Value::Null;
        if policy.is_some() {
            event["evidence_spans"]["start_date"] = json!(refs);
        }
        relative = Some(proof);
    }
    if text(&event, "start_date").is_empty() {
        return Err(invalid("missing deadline"));
    }
    for field in [
        "start_date",
        "end_date",
        "start_time",
        "end_time",
        "project_name",
    ] {
        let value = text(&event, field);
        if value.is_empty() {
            continue;
        }
        if field.ends_with("date") {
            let refs = spans(&event, field)?;
            if !(tracking.is_some()
                || relative.is_some()
                || input.verifies_date(value, &refs)?
                || field == "end_date" && overnight(input, &event, &refs)?)
            {
                return Err(invalid("unsupported date"));
            }
        } else if field.ends_with("time") {
            if !crate::source_clocks::clock_in(&evidence(input, &event, field)?, value)? {
                return Err(invalid("unsupported clock"));
            }
        } else if value != "未載明"
            && !compact(&evidence(input, &event, field)?).contains(&compact(value))
        {
            return Err(invalid("unsupported project"));
        }
    }
    Ok(Candidate {
        event: event
            .as_object()
            .ok_or_else(|| invalid("invalid event"))?
            .clone(),
        action_evidence: action,
        relative,
        tracking,
    })
}
fn row(candidate: &Candidate, doc: &Value, input: &Input, valves: &Value) -> Result<CalendarRow> {
    let e = Value::Object(candidate.event.clone());
    let mut row = std::array::from_fn(|_| String::new());
    let title = match (&candidate.tracking, &candidate.relative, input.shared) {
        (Some(_), _, true) => format!("【追蹤提醒】{}", text(&e, "title")),
        (_, Some(_), true) => format!("【期限推估】{}", text(&e, "title")),
        _ => text(&e, "title").to_owned(),
    };
    let (name, notice) = crate::format_ai_title(&title, e["project_name"].as_str())?;
    row[0] = text(doc, "handler_name").into();
    row[1] = name;
    row[2] = text(&e, "start_date").replace('-', "/");
    row[4] = text(&e, "start_time").into();
    row[5] = text(&e, "end_date").replace('-', "/");
    row[7] = text(&e, "end_time").into();
    let all_day = row[4].is_empty() && row[7].is_empty();
    if all_day && row[5].is_empty() && e["tentative_schedule"].is_null() {
        row[5] = row[2].clone();
    }
    row[9] = if all_day { "真" } else { "假" }.into();
    row[11] = format!(
        "辦理事項：{}\n公文主旨：{}\n原文：{}",
        text(&e, "action"),
        text(doc, "subject"),
        candidate.action_evidence
    );
    if !notice.is_empty() {
        row[11].push('\n');
        row[11].push_str(&notice);
    }
    if let Some(proof) = &candidate.relative {
        row[11].push_str(&format!(
            "\n推估期限：{}，起算依據：{}。",
            text(proof, "deadline"),
            text(proof, "anchor_source")
        ));
    }
    if input.shared
        && let Some(proof) = &candidate.relative
    {
        let rule = if proof["day_type"] == "working_days" {
            "工作日僅排除週末，公司假日與補班待核對。"
        } else {
            "依曆日試算，假日順延待核對。"
        };
        row[11].push_str(&format!(
            "\nAI 推估期限（供追蹤提醒，待核對）。起算日 {}。{rule}",
            text(proof, "anchor_date")
        ));
    }
    if let Some(proof) = &candidate.tracking {
        row[11].push_str(&format!("\nAI 推估追蹤提醒（非公文明定期限，請核對）\n起算依據：{} {}\nAI 建議 {} 個曆日後追蹤：{}\nAI 推估理由：{}", text(proof,"anchor_source"),text(proof,"anchor_date"),proof["days_after_anchor"],text(proof,"reminder_date"),text(proof,"reason")));
    }
    let context = input.event_context(&e)?;
    if !context.is_empty() && !input.shared {
        row[11].push_str("\n公文內容：\n");
        row[11].push_str(&context);
    }
    for (index, key, fallback, valid) in [
        (10, "calendar_default_private", "假", &["", "假", "真"][..]),
        (
            12,
            "calendar_default_priority",
            "普通",
            &["", "低", "普通", "高"][..],
        ),
        (20, "calendar_default_completed", "0", &["", "0", "1"][..]),
    ] {
        let value = valves
            .get(key)
            .map_or(Some(fallback), Value::as_str)
            .ok_or_else(|| invalid("invalid calendar policy"))?;
        if !valid.contains(&value) {
            return Err(invalid("invalid calendar policy"));
        }
        row[index] = value.to_owned();
    }
    row[14] = text(doc, "reference_number").into();
    row[15] = text(&doc["issued"], "roc").into();
    row[16] = text(doc, "recipient").into();
    row[17] = text(&e, "responsible_party").into();
    row[18] = text(doc, "handling_unit").into();
    if !e["tentative_schedule"].is_null() {
        let values = crate::HEADERS
            .iter()
            .zip(&row)
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect();
        let result = dates::schedule(
            Value::Object(values),
            &serde_json::from_value(e["tentative_schedule"].clone())?,
        )
        .map_err(invalid)?;
        row = std::array::from_fn(|i| text(&result, crate::HEADERS[i]).into());
    }
    if input.shared {
        // The EIP project matcher reads a standalone 工程名稱 heading. Keep quoted
        // attachment text out of that machine-readable field.
        row[11] = row[11]
            .lines()
            .map(|line| {
                if ["工程名稱", "公文內容：", "地點：", "辦理人／單位："]
                    .iter()
                    .any(|label| line.trim_start().starts_with(label))
                {
                    format!("引文：{line}")
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let project = text(&e, "project_name").trim();
        if !project.is_empty() && project != "未載明" {
            if project.chars().any(char::is_control) {
                return Err(invalid("工程名稱格式無效。"));
            }
            row[11] = format!("工程名稱：{project}\n{}", row[11]);
        }
        if !context.is_empty() {
            // The original reconciliation parser recognises this exact delimiter.
            row[11].push_str("\n\n公文內容：\n");
            for (index, line) in context.lines().enumerate() {
                if index > 0 {
                    row[11].push('\n');
                }
                if line.trim_start().starts_with("工程名稱") {
                    row[11].push_str("引文：");
                }
                row[11].push_str(line);
            }
        }
    }
    Ok(row)
}
/// Construct the reviewer input locally, including the original line-numbered attachments.
pub fn candidates(
    analysis: &Value,
    sources: Vec<Source>,
    doc: &Value,
) -> Result<(Input, Vec<String>)> {
    collect(analysis, sources, doc, None)
}
fn collect(
    analysis: &Value,
    sources: Vec<Source>,
    doc: &Value,
    policy: Option<&DatePolicy>,
) -> Result<(Input, Vec<String>)> {
    let mut input = Input {
        sources,
        model_sources: None,
        candidates: vec![],
        shared: false,
    };
    let mut warnings = vec![];
    for event in analysis["events"]
        .as_array()
        .ok_or_else(|| invalid("missing events"))?
    {
        match event["status"].as_str() {
            Some("current") => match candidate(&input, event.clone(), doc, policy) {
                Ok(c) => input.candidates.push(c),
                Err(_) => warnings.push("有行程未通過附件原文核對，請確認後重新選取。".into()),
            },
            Some("needs_review") => warnings.push("有行程日期或責任歸屬待確認。".into()),
            Some("historical" | "cancelled" | "out_of_scope") => (),
            _ => return Err(invalid("invalid event status")),
        }
    }
    Ok((input, warnings))
}

pub fn project(
    input: &Input,
    reviewed: Review,
    doc: &Value,
    valves: &Value,
    mut warnings: Vec<String>,
) -> Result<(Vec<CalendarRow>, Vec<String>)> {
    warnings.extend(reviewed.issues);
    let mut rows = vec![];
    if reviewed.approved {
        for check in reviewed
            .checks
            .into_iter()
            .filter(|c| c.decision == Decision::Keep)
        {
            rows.push(row(&input.candidates[check.index], doc, input, valves)?);
        }
    }
    Ok((rows, warnings))
}

// A reviewer can identify duplicates, but only identical verified projects and time slots can merge.
fn consolidate(input: &mut Input, reviewed: &Review) -> Result<()> {
    for check in reviewed
        .checks
        .iter()
        .filter(|c| c.decision == Decision::Merge)
    {
        let target_index = check.target.ok_or_else(|| invalid("缺少合併目標。"))?;
        let source = &input.candidates[check.index];
        let target = &input.candidates[target_index];
        if source.tracking.is_some() != target.tracking.is_some()
            || [
                "project_name",
                "start_date",
                "end_date",
                "start_time",
                "end_time",
            ]
            .iter()
            .any(|k| source.event.get(*k) != target.event.get(*k))
        {
            return Err(invalid("合併行程的工程、類型或起訖不一致，請核對。"));
        }
        for key in ["description_spans", "preparation_reminders"] {
            let Some(values) = input.candidates[check.index]
                .event
                .get(key)
                .and_then(Value::as_array)
                .cloned()
            else {
                continue;
            };
            let items = input.candidates[target_index]
                .event
                .entry(key)
                .or_insert_with(|| json!([]));
            items
                .as_array_mut()
                .ok_or_else(|| invalid("合併行程欄位格式無效。"))?
                .extend(values);
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct AutomaticCalendar {
    pub rows: Vec<CalendarRow>,
    pub warnings: Vec<String>,
    pub notices: Vec<String>,
    pub date_estimates: Vec<Value>,
    pub tracking_reminders: Vec<Value>,
}

fn audit(input: &Input, reviewed: &Review, doc: &Value) -> (Vec<Value>, Vec<Value>) {
    let mut estimates = vec![];
    let mut tracking = vec![];
    if reviewed.approved && reviewed.issues.is_empty() {
        for check in reviewed
            .checks
            .iter()
            .filter(|c| c.decision == Decision::Keep)
        {
            let candidate = &input.candidates[check.index];
            if let Some(proof) = &candidate.relative {
                let mut value = proof.clone();
                value.as_object_mut().unwrap().remove("source_digest");
                value["estimated"] = json!(true);
                value["receipt_date_recorded"] = json!(proof["anchor_source"] == "EIP 收文日期");
                value["holiday_rules_verified"] = json!(false);
                value["reference_number"] = doc["reference_number"].clone();
                estimates.push(value);
            }
            if let Some(proof) = &candidate.tracking {
                let mut value = proof.clone();
                value["reference_number"] = doc["reference_number"].clone();
                tracking.push(value);
            }
        }
    }
    (estimates, tracking)
}

/// Produce owner-authorised rows only after the reviewer independently cites the original lines.
/// The same durable reservation protects retries, cached decisions, and uncertain paid calls.
pub async fn automatic<F, Fut>(
    analysis: &Value,
    sources: Vec<Source>,
    doc: &Value,
    valves: &Value,
    job: &group_analysis::Input,
    settings: &group_analysis::Settings,
    catalog: &OutputCatalog,
    detail: &Value,
    subject: &str,
    authorize: F,
) -> Result<AutomaticCalendar>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<String>>,
{
    review_calendar(
        analysis,
        sources,
        doc,
        valves,
        job,
        settings,
        catalog,
        Some(detail),
        subject,
        authorize,
    )
    .await
}

/// Review events from a chat upload. Relative EIP receipt dates require an EIP flow,
/// whereas preparation suggestions use the chat Function's own valve.
pub async fn interactive<F, Fut>(
    analysis: &Value,
    sources: Vec<Source>,
    doc: &Value,
    valves: &Value,
    job: &group_analysis::Input,
    settings: &group_analysis::Settings,
    catalog: &OutputCatalog,
    subject: &str,
    authorize: F,
) -> Result<AutomaticCalendar>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<String>>,
{
    review_calendar(
        analysis, sources, doc, valves, job, settings, catalog, None, subject, authorize,
    )
    .await
}

async fn review_calendar<F, Fut>(
    analysis: &Value,
    sources: Vec<Source>,
    doc: &Value,
    valves: &Value,
    job: &group_analysis::Input,
    settings: &group_analysis::Settings,
    catalog: &OutputCatalog,
    detail: Option<&Value>,
    subject: &str,
    authorize: F,
) -> Result<AutomaticCalendar>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let policy = DatePolicy::new(
        doc,
        detail.unwrap_or(&Value::Null),
        settings.automatic_tracking.unwrap_or(false),
    )?;
    let preparations = if detail.is_some() {
        policy.tracking
    } else {
        valves["calendar_ai_preparation_reminders"]
            .as_bool()
            .unwrap_or(true)
    };
    let (mut input, warnings) = collect(analysis, sources, doc, detail.map(|_| &policy))?;
    if input.candidates.is_empty() || !warnings.is_empty() {
        return Ok(AutomaticCalendar {
            warnings,
            ..Default::default()
        });
    }
    input.shared = detail.is_some();
    let check = || async {
        if authorize().await? != subject {
            return Err(invalid("公文計費身分已變更。"));
        }
        Ok(())
    };
    check().await?;
    let prepared = input.prepare()?;
    let request = settings.calendar_review(
        semantic_review::Prepared {
            prompt: prepared.prompt,
            message: prepared.message.clone(),
        },
        semantic_review::review_schema(),
        subject,
    )?;
    let reviewed = cached_review(
        catalog,
        job,
        subject,
        request,
        "calendar-source-review",
        &check,
        |value| semantic_review::review(&input, serde_json::from_value(value.clone())?),
    )
    .await?;
    consolidate(&mut input, &reviewed)?;
    let mut notices = vec![];
    let mut additions = vec![];
    if preparations && reviewed.approved && reviewed.issues.is_empty() {
        let prepared = input.prepare()?;
        // Preparation suggestions are optional. Their failure must not discard an independently
        // accepted anchor event. Recheck the authority after the optional stage on every path.
        let result: Result<_> = async {
            let proposals = preparations::Proposals::new(&input, &prepared.message, &reviewed)?;
            let Some(projection) = proposals.prepare(&prepared.message) else {
                return Ok((vec![], vec![]));
            };
            let request = settings.calendar_review(
                projection,
                group_analysis::AUTOMATIC_PROMPTS["preparation_schema"].clone(),
                subject,
            )?;
            let kept = cached_review(
                catalog,
                job,
                subject,
                request,
                "preparation-review",
                &check,
                |value| proposals.validate(&input, value),
            )
            .await?;
            let (rows, mut notices) = proposals.rows(&kept, &input, doc, valves, &policy.today)?;
            if kept.len() < proposals.len() {
                notices.push("部分 AI 事前準備建議未通過獨立核對，未加入行事曆。".into());
            }
            Ok((rows, notices))
        }
        .await;
        check().await?;
        match result {
            Ok((extra, notes)) => {
                additions = extra;
                notices = notes;
            }
            Err(_) => {
                notices.push("事前準備提醒未通過獨立核對或核對服務暫不可用，原定行程保留。".into())
            }
        }
    }
    let (date_estimates, tracking_reminders) = audit(&input, &reviewed, doc);
    let (mut rows, warnings) = project(&input, reviewed, doc, valves, warnings)?;
    rows.extend(additions);
    Ok(AutomaticCalendar {
        rows,
        warnings,
        notices,
        date_estimates,
        tracking_reminders,
    })
}

pub(crate) async fn cached_review<F, Fut, T>(
    catalog: &OutputCatalog,
    job: &group_analysis::Input,
    subject: &str,
    request: crate::model_transport::Request,
    stage: &str,
    check: F,
    validate: impl Fn(&Value) -> Result<T>,
) -> Result<T>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<()>>,
{
    check().await?;
    let scope = "eip-automatic-calendar-review-v1";
    let key = cache_key(
        scope,
        stage,
        vec![
            json!(job.owner),
            json!(subject),
            json!(request.base),
            request.body.clone(),
        ],
    );
    let reservation = catalog.reserve_analysis(scope, &key).await?;
    let register = async {
        catalog
            .analysis_use(scope, &key, &job.owner, &job.job)
            .await?;
        check().await
    }
    .await;
    if let Err(e) = register {
        if let Reservation::Producer(lease) = reservation {
            lease.not_started().await?;
        }
        return Err(e);
    }
    let reviewed = match reservation {
        Reservation::Ready(value) => validate(&value)?,
        Reservation::Producer(lease) => {
            let reply = request.execute_with_status(true).await;
            if reply["error"] == "http" && reply["status"] == 429 {
                lease.not_started().await?;
                return Err(invalid("行事曆核對服務暫時達流量限制。"));
            }
            let value = reply
                .get("value")
                .ok_or_else(|| invalid("未取得完整的行事曆核對結果。"))?;
            let reviewed = validate(value)?;
            lease.publish(value.clone()).await?;
            reviewed
        }
    };
    check().await?;
    Ok(reviewed)
}
