//! Prepare a private CSV. Applying it to the calendar is a separate human action.
use crate::bound_reads::{self, eip::Scope, Error};
fn invalid() -> Error {
    Error::Denied("invalid_arguments", "工具參數格式或範圍不符。")
}
use chrono::{Datelike, NaiveDate, NaiveTime};
use document_workflow::{CalendarRow, CsvFormat};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use uuid::Uuid;

fn date(value: &Value) -> Result<NaiveDate, Error> {
    let v = value.as_str().ok_or(invalid())?;
    let d = NaiveDate::parse_from_str(v, "%Y-%m-%d").map_err(|_| invalid())?;
    if v.len() != 10 || d.year() < 1 || d.format("%Y-%m-%d").to_string() != v {
        return Err(invalid());
    }
    Ok(d)
}
fn time(v: &str) -> Result<NaiveTime, Error> {
    let t = NaiveTime::parse_from_str(v, "%H:%M").map_err(|_| invalid())?;
    if t.format("%H:%M").to_string() != v {
        return Err(invalid());
    }
    Ok(t)
}
fn weekday(d: NaiveDate) -> String {
    format!(
        "星期{}",
        ["一", "二", "三", "四", "五", "六", "日"][d.weekday().num_days_from_monday() as usize]
    )
}

fn events(args: &Value) -> Result<(Vec<CalendarRow>, Vec<Value>, Vec<Value>), Error> {
    let mut rows = vec![];
    let mut normalized = vec![];
    let mut view = vec![];
    let mut seen = HashSet::new();
    for raw in args["events"].as_array().ok_or(invalid())? {
        if !raw.as_object().is_some_and(|o| {
            o.keys().all(|s| {
                matches!(
                    s.as_str(),
                    "subject"
                        | "description"
                        | "start_date"
                        | "end_date"
                        | "all_day"
                        | "start_time"
                        | "end_time"
                )
            })
        }) {
            return Err(invalid());
        }
        let mut event = raw.clone();
        for key in ["start_time", "end_time", "description"] {
            if event.get(key).is_none() {
                event[key] = json!("")
            }
        }
        let subject = event["subject"].as_str().ok_or(invalid())?;
        let description = event["description"].as_str().ok_or(invalid())?;
        if subject.trim().is_empty()
            || [subject, description].iter().any(|v| {
                v.trim_start().starts_with(['=', '+', '-', '@'])
                    || v.chars()
                        .any(|c| c < ' ' && !matches!(c, '\r' | '\t' | '\n'))
            })
        {
            return Err(invalid());
        }
        let a = date(&event["start_date"])?;
        let b = date(&event["end_date"])?;
        if !(0..=366).contains(&(b - a).num_days()) {
            return Err(invalid());
        }
        let start = event["start_time"].as_str().ok_or(invalid())?;
        let end = event["end_time"].as_str().ok_or(invalid())?;
        let all = event["all_day"].as_bool().ok_or(invalid())?;
        if all {
            if !start.is_empty() || !end.is_empty() {
                return Err(invalid());
            }
        } else if a.and_time(time(start)?) >= b.and_time(time(end)?) {
            return Err(invalid());
        }
        if !seen.insert(bound_reads::json_text(&event)) {
            return Err(invalid());
        }
        let mut row: CalendarRow = std::array::from_fn(|_| String::new());
        for (idx, value) in [
            (1, subject),
            (4, start),
            (7, end),
            (9, if all { "真" } else { "假" }),
            (10, "真"),
            (11, description),
            (12, "普通"),
        ] {
            row[idx] = value.to_owned()
        }
        row[2] = a.format("%Y/%m/%d").to_string();
        row[5] = b.format("%Y/%m/%d").to_string();
        rows.push(row);
        normalized.push(event.clone());
        event["start_weekday"] = json!(weekday(a));
        event["end_weekday"] = json!(weekday(b));
        view.push(event);
    }
    normalized.sort_by_key(bound_reads::canonical);
    Ok((rows, normalized, view))
}

pub async fn prepare(scope: &Scope<'_>, args: &Value) -> Result<Value, Error> {
    let id = scope.id;
    if !args["events"]
        .as_array()
        .is_some_and(|e| (1..=20).contains(&e.len()))
    {
        return Err(invalid());
    }
    let (rows, canonical, events) = events(args)?;
    let digest = format!(
        "{:x}",
        Sha256::digest(bound_reads::json_text(&json!(canonical)))
    );
    let key = format!("calendar_prepare:{digest}");
    let args_hash = format!(
        "{:x}",
        Sha256::digest(bound_reads::json_text(&json!({"events":canonical})))
    );
    let mut csv = csv::WriterBuilder::new()
        .quote_style(csv::QuoteStyle::Always)
        .terminator(csv::Terminator::CRLF)
        .from_writer(vec![0xef, 0xbb, 0xbf]);
    csv.write_record(document_workflow::HEADERS)
        .map_err(|_| invalid())?;
    for row in &rows {
        csv.write_record(row).map_err(|_| invalid())?;
    }
    let bytes = csv.into_inner().map_err(|_| invalid())?;
    document_workflow::parse_csv(&bytes, CsvFormat::Plain, None).map_err(|_| invalid())?;
    let mut tx = scope.db.begin().await?;
    let hash = Sha256::digest(format!("{}:mutations", scope.schema));
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(i64::from_be_bytes(hash[..8].try_into().unwrap()))
        .execute(&mut *tx)
        .await?;
    let lock = Sha256::digest(format!(
        "{}:job:{}",
        scope.schema,
        bound_reads::ascii_json(&json!([scope.owner, id]).to_string())
    ));
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(i64::from_be_bytes(lock[..8].try_into().unwrap()))
        .execute(&mut *tx)
        .await?;
    scope.grant.check(&mut tx, &scope.rev).await?;
    let old: Option<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT name,args_hash,result FROM tool_receipts WHERE owner=$1 AND job=$2 AND call_id=$3",
    )
    .bind(scope.owner)
    .bind(id)
    .bind(&key)
    .fetch_optional(&mut *tx)
    .await?;
    let result = if let Some((name, hash, cached)) = old {
        if name != "eip_calendar_prepare" || hash != args_hash || cached.is_none() {
            return Err(Error::Denied(
                "request_changed",
                "先前準備結果不明或參數已變更。",
            ));
        }
        serde_json::from_str(&cached.unwrap()).map_err(|_| Error::Unavailable)?
    } else {
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM tool_receipts WHERE owner=$1 AND job=$2 AND name='eip_calendar_prepare'").bind(scope.owner).bind(id).fetch_one(&mut *tx).await?;
        if count >= 4 {
            return Err(Error::Denied(
                "operation_limit",
                "已達本工作行事曆預覽上限。",
            ));
        }
        let finalized: Option<bool> =
            sqlx::query_scalar("SELECT delivery_finalized FROM jobs WHERE id=$1 AND owner=$2")
                .bind(id)
                .bind(scope.owner)
                .fetch_optional(&mut *tx)
                .await?;
        if finalized != Some(false) {
            return Err(Error::Denied(
                "resource_unavailable",
                "此工作不可再新增成果。",
            ));
        }
        let file = Uuid::new_v4().to_string();
        let name = format!("行事曆待確認_{}.csv", &digest[..10]);
        let sha = format!("{:x}", Sha256::digest(&bytes));
        sqlx::query("INSERT INTO artifacts(id,job,owner,name,sha,data) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(&file)
            .bind(id)
            .bind(scope.owner)
            .bind(&name)
            .bind(&sha)
            .bind(&bytes)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO eip_calendar_sources(owner,job,artifact,revision) VALUES($1,$2,$3,$4)",
        )
        .bind(scope.owner)
        .bind(id)
        .bind(&file)
        .bind(&scope.rev)
        .execute(&mut *tx)
        .await?;
        let result = json!({"status":"prepared_not_written","files":[{"id":file,"name":name,"sha256":sha}],"events":events,"timezone":"Asia/Taipei","workspace":"/agents","notice":"僅建立待確認 CSV，尚未新增行程。請在工作台點預覽行事曆匯入並本人確認；僅私人、不分享不寄信。不等於已設定系統通知。"});
        sqlx::query("INSERT INTO tool_receipts(owner,job,call_id,name,args_hash,result) VALUES($1,$2,$3,'eip_calendar_prepare',$4,$5)").bind(scope.owner).bind(id).bind(&key).bind(args_hash).bind(result.to_string()).execute(&mut *tx).await?;
        result
    };
    scope.grant.check(&mut tx, &scope.rev).await?;
    tx.commit().await?;
    Ok(result)
}
