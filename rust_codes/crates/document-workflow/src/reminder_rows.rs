//! Derive owner-requested reminders exclusively from verified calendar rows.
use crate::{Result, invalid};
use chrono::{Datelike, NaiveDate, TimeDelta};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}
fn trim(s: &str) -> &str {
    s.trim_matches(crate::dates::space)
}
fn supported(d: NaiveDate) -> bool {
    (1..=9999).contains(&d.year())
}
fn event_key(row: &Value) -> [u8; 32] {
    let mut sha = Sha256::new();
    for key in [
        "Custom Field1",
        "Start Date",
        "Start Time(24hr)",
        "Subject",
        "Description",
    ] {
        sha.update(trim(text(row, key)).as_bytes());
        sha.update([31]);
    }
    sha.finalize().into()
}
fn user_reminder(base: &Value, title: &str, offset: i32, all_day: bool) -> Result<Value> {
    let raw = trim(text(base, "Start Date"));
    let base_date =
        NaiveDate::parse_from_str(raw, "%Y/%m/%d").map_err(|_| invalid("日期格式無效。"))?;
    let d = base_date
        .checked_add_signed(TimeDelta::days(i64::from(offset)))
        .filter(|&d| supported(d))
        .ok_or_else(|| invalid("date value out of range"))?;
    let day = d.format("%Y/%m/%d").to_string();
    let subject = trim(text(base, "Subject"));
    let subject = if subject.is_empty() {
        title.to_owned()
    } else {
        format!("{title}：{subject}")
    };
    let original = trim(text(base, "Description"));
    let direction = if offset < 0 { "前" } else { "後" };
    let mut description = format!(
        "使用者建立的追蹤提醒：基準期限 {raw}，{} 天{direction}。",
        offset.unsigned_abs()
    );
    if !original.is_empty() {
        description = format!("{original}\n\n{description}")
    }
    let mut row = base.clone();
    for (k,v) in json!({"Name":"","Subject":subject,"Start Date":day,"End Date":day,"Start Time":"","Start Time(24hr)":"","End Time":"","End Time(24hr)":"","Work Hour":"","All day event":if all_day{"真"}else{text(base,"All day event")},"Description":description,"Report Status":"","Completed":"0"}).as_object().unwrap(){row[k]=v.clone();}
    Ok(row)
}
pub fn transform(
    base: &[Value],
    ops: Vec<(String, String, i32, bool)>,
    selected: HashMap<usize, i64>,
    preview: bool,
) -> Result<Value> {
    let mut seen: HashSet<_> = base.iter().map(event_key).collect();
    let (mut additions, mut reports) = (Vec::new(), Vec::new());
    for (i, (title, target, offset, all_day)) in ops.into_iter().enumerate() {
        let mut message = String::new();
        let before = additions.len();
        let mut targets = 0..base.len();
        if base.is_empty() {
            message = "公文沒有已驗證的期限，無法建立相對提醒。".into()
        } else if target != "all_verified_deadlines" {
            if let Some(index) = selected.get(&i) {
                if let Some(index) = usize::try_from(*index).ok().filter(|&n| n < base.len()) {
                    targets = index..index + 1
                } else {
                    message = "指定的期限不在本次已驗證範圍；未建立提醒。".into()
                }
            } else if base.len() == 1 {
                targets = 0..1
            } else {
                message = format!(
                    "本批公文有 {} 項已驗證期限；請指定要套用哪一項，或改為所有期限。",
                    base.len()
                )
            }
        }
        if message.is_empty() {
            for n in targets {
                let reminder = user_reminder(&base[n], &title, offset, all_day)?;
                if seen.insert(event_key(&reminder)) {
                    additions.push((n, reminder));
                }
            }
        }
        reports
            .push(json!({"title":title,"applied":additions.len()-before,"clarification":message}));
    }
    Ok(json!({"additions":additions,"reports":reports,"unique":preview.then_some(seen.len())}))
}
