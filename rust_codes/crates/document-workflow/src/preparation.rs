//! Project a reviewed preparation suggestion onto the original approved calendar row.
use crate::{
    dates::{parse_date as date, space},
    format_ai_title,
};
use chrono::{Datelike, Days, NaiveTime};
use serde_json::{Value, json};
const PREP_INVALID: &str = "有 AI 準備建議的內容、時段或依據未通過檢查，未加入提醒；原定行程保留。";
const PREP_OVERFLOW: &str = "有 AI 準備提醒超出可表示的日期範圍，未加入；原定行程保留。";
const PREP_PAST: &str = "有 AI 準備提醒日期已過或早於發文日，未補排；原定行程保留。";
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
fn trim(s: &str) -> &str {
    s.trim_matches(space)
}
pub(crate) fn projection(
    row: &Value,
    s: &Value,
    project: &str,
    earliest: &str,
) -> Result<Value, &'static str> {
    let field = |k| text(row, k);
    let action = trim(text(s, "action"));
    let reason = trim(text(s, "reason"));
    let start = text(s, "start_time");
    let end = text(s, "end_time");
    let notice = |s| Ok(json!({"notice":s}));
    if action.is_empty() || reason.is_empty() || end <= start {
        return notice(PREP_INVALID);
    }
    let Ok((title, title_notice)) = format_ai_title(&format!("準備提醒：{action}"), Some(project))
    else {
        return notice(PREP_INVALID);
    };
    let anchor = date(&field("Start Date").replace('/', "-"))?;
    let offset = text(s, "days_before");
    let Some(scheduled) = offset
        .parse()
        .ok()
        .and_then(|n| anchor.checked_sub_days(Days::new(n)))
        .filter(|d| (1..=9999).contains(&d.year()))
    else {
        return notice(PREP_OVERFLOW);
    };
    if scheduled < date(earliest)? {
        return notice(PREP_PAST);
    }
    let clock = |s| NaiveTime::parse_from_str(s, "%H:%M").map_err(|_| PREP_INVALID);
    let mins = (clock(end)? - clock(start)?).num_minutes();
    let hundredths = (mins * 100 + 30) / 60;
    let duration = format!("{}.{:02}", hundredths / 100, hundredths % 100)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned();
    let scheduled_display = scheduled.format("%Y/%m/%d").to_string();
    // CalendarValues converts through the existing ROC DocumentDate representation.
    let csv_day = if scheduled.year() >= 3822 {
        scheduled
            .with_year(scheduled.year() - 1911)
            .ok_or_else(|| "day is out of range for month")?
            .format("%Y/%m/%d")
            .to_string()
    } else {
        scheduled_display.clone()
    };
    let unknown = |k| {
        if field(k).is_empty() {
            "未載明"
        } else {
            field(k)
        }
    };
    let parts = [
        "AI 建議準備提醒（非公文明訂期限）".into(),
        format!("準備事項：{action}"),
        format!(
            "基準行程：{}\n原定日期：{}\n建議提前 {offset} 天：{scheduled_display}",
            field("Subject"),
            field("Start Date")
        ),
        format!(
            "AI 建議時段（台北時間）：{start}–{end}，預估工時 {duration} 小時；可依實際工作安排調整，非公文明訂時間。"
        ),
        format!("安排理由：{reason}"),
        title_notice,
        format!("公文內容：\n{}", field("Description")),
    ];
    let changes = json!({"Name":"AI填寫","Subject":title,"Start Date":csv_day,"End Date":csv_day,
        "Start Time":format!("{start}:00"),"Start Time(24hr)":start,"End Time":format!("{end}:00"),"End Time(24hr)":end,"Work Hour":duration,"All day event":"假","Private":"真","Custom Field3":unknown("Custom Field3"),"Custom Field4":"待指派（AI建議）","Custom Field5":unknown("Custom Field5"),"Report Status":"待辦","Completed":"0","Description":parts.into_iter().filter(|s|!s.is_empty()).collect::<Vec<_>>().join("\n\n")});
    Ok(json!({"changes":changes,"anchor":anchor.to_string(),"scheduled":scheduled.to_string()}))
}
