use crate::calendar::{clock, display_clock, format_date, parse_date};
use crate::{
    ALL_DAY, CalendarRow, DESCRIPTION, END_24, END_DATE, END_TIME, INVALID_ROW, LIMIT,
    MIDNIGHT_HEADING, Result, START_24, START_DATE, START_TIME, invalid,
};
use chrono::{NaiveDateTime, TimeDelta, Timelike};
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

static TIMED_SEGMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"\nEIP 跨日分段：完整區間 (\d{4}/\d{2}/\d{2} \d{2}:\d{2})–(\d{4}/\d{2}/\d{2} \d{2}:\d{2})；本段 \d{4}/\d{2}/\d{2} \d{2}:\d{2}–\d{2}:\d{2}，非新增獨立任務。\z"
).unwrap()
});
pub(super) static ALL_DAY_SEGMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"\nEIP 全天跨日分段：完整區間 (\d{4}/\d{2}/\d{2})–(\d{4}/\d{2}/\d{2})；本段 (\d{4}/\d{2}/\d{2})，非新增獨立任務。\z"
).unwrap()
});
static MIDNIGHT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\A{}\n原定時段：(\d{{4}}/\d{{2}}/\d{{2}}) 00:00–((?:[01]\d|2[0-4]):[0-5]\d)\n\n",
        regex::escape(MIDNIGHT_HEADING)
    ))
    .unwrap()
});

fn capacity() -> Box<dyn std::error::Error + Send + Sync> {
    invalid("跨日分段後超過 EIP 單次 100 筆上限，請分批處理。")
}

pub(super) fn segment(rows: &[CalendarRow]) -> Result<Vec<CalendarRow>> {
    let mut events = Vec::new();
    for row in rows {
        let start_day = parse_date(&row[START_DATE])?;
        let end_day = parse_date(&row[END_DATE])?;
        if end_day < start_day {
            return Err(invalid(INVALID_ROW));
        }
        if row[ALL_DAY] == "真" {
            if start_day == end_day {
                events.push(row.clone());
            } else {
                let count = (end_day - start_day).num_days() + 1;
                if count > (LIMIT - events.len()) as i64 {
                    return Err(capacity());
                }
                for offset in 0..count {
                    let mut part = row.clone();
                    let day = format_date(start_day + TimeDelta::days(offset));
                    part[START_DATE].clone_from(&day);
                    part[END_DATE].clone_from(&day);
                    part[DESCRIPTION].push_str(&format!(
                        "\nEIP 全天跨日分段：完整區間 {}–{}；本段 {day}，非新增獨立任務。",
                        row[START_DATE], row[END_DATE]
                    ));
                    events.push(part);
                }
            }
        } else {
            let start_clock = clock(row, START_TIME)?.ok_or_else(|| invalid(INVALID_ROW))?;
            let end_clock = clock(row, END_TIME)?.ok_or_else(|| invalid(INVALID_ROW))?;
            let start =
                start_day.and_hms_opt(0, 0, 0).unwrap() + TimeDelta::minutes(start_clock.into());
            let end = end_day.and_hms_opt(0, 0, 0).unwrap() + TimeDelta::minutes(end_clock.into());
            if end < start {
                return Err(invalid("行程結束時間早於開始時間，請先修正 CSV。"));
            }
            if start_day == end_day {
                events.push(row.clone());
            } else {
                let count = (end.date() - start.date()).num_days()
                    + i64::from(end.hour() != 0 || end.minute() != 0);
                if count > (LIMIT - events.len()) as i64 {
                    return Err(capacity());
                }
                let mut cursor = start;
                while cursor < end {
                    let midnight = cursor.date().and_hms_opt(0, 0, 0).unwrap() + TimeDelta::days(1);
                    let stop = midnight.min(end);
                    let end_clock = if stop == midnight {
                        "24:00".to_string()
                    } else {
                        stop.format("%H:%M").to_string()
                    };
                    let day = format_date(cursor.date());
                    let mut part = row.clone();
                    part[START_DATE].clone_from(&day);
                    part[END_DATE] = day;
                    part[START_TIME].clear();
                    part[START_24] = cursor.format("%H:%M").to_string();
                    part[END_TIME].clear();
                    part[END_24].clone_from(&end_clock);
                    let stamp = "%Y/%m/%d %H:%M";
                    part[DESCRIPTION].push_str(&format!(
                        "\nEIP 跨日分段：完整區間 {}–{}；本段 {}–{end_clock}，非新增獨立任務。",
                        start.format(stamp),
                        end.format(stamp),
                        cursor.format(stamp)
                    ));
                    events.push(part);
                    cursor = stop;
                }
            }
        }
        if events.len() > LIMIT {
            return Err(capacity());
        }
    }
    Ok(events)
}

pub(super) fn midnight_reminder(row: &mut CalendarRow) -> Result<()> {
    if row[ALL_DAY] != "假" || clock(row, START_TIME)? != Some(0) {
        return Ok(());
    }
    if row[START_DATE] != row[END_DATE] {
        return Err(invalid("零時相容提醒必須先依日期分段。"));
    }
    let end = clock(row, END_TIME)?.ok_or_else(|| invalid(INVALID_ROW))?;
    row[ALL_DAY] = "真".into();
    for k in [START_TIME, START_24, END_TIME, END_24] {
        row[k].clear();
    }
    row[DESCRIPTION] = format!(
        "{MIDNIGHT_HEADING}\n原定時段：{} 00:00–{:02}:{:02}\n\n{}",
        row[START_DATE],
        end / 60,
        end % 60,
        row[DESCRIPTION]
    );
    Ok(())
}

pub(super) fn restore_midnight(row: &mut CalendarRow) -> Result<()> {
    let Some(captures) = MIDNIGHT.captures(&row[DESCRIPTION]) else {
        return Ok(());
    };
    if row[ALL_DAY] != "真"
        || row[START_DATE] != row[END_DATE]
        || row[START_DATE] != captures[1]
        || [START_TIME, START_24, END_TIME, END_24]
            .iter()
            .any(|i| !row[*i].is_empty())
    {
        return Err(invalid(
            "零時相容提醒的日期、全天設定或欄位已變更，請核對原始 CSV。",
        ));
    }
    let end = captures[2].to_owned();
    let heading_len = captures.get(0).unwrap().end();
    row[ALL_DAY] = "假".into();
    row[START_24] = "00:00".into();
    row[END_24] = end;
    row[DESCRIPTION].drain(..heading_len);
    Ok(())
}

pub(super) fn segment_key(mut row: CalendarRow) -> Result<CalendarRow> {
    for col in [START_TIME, END_TIME] {
        row[col] = clock(&row, col)?.map_or_else(String::new, |m| display_clock(m, false));
    }
    Ok(row)
}

pub(super) fn verify_generated_segments(
    rows: &[CalendarRow],
) -> Result<HashMap<CalendarRow, CalendarRow>> {
    let mut verified = HashMap::new();
    let mut groups: HashMap<CalendarRow, Vec<CalendarRow>> = HashMap::new();
    for row in rows {
        let all_day = row[ALL_DAY] == "真";
        let pattern = if all_day {
            &*ALL_DAY_SEGMENT
        } else {
            &*TIMED_SEGMENT
        };
        let Some(found) = pattern.captures(&row[DESCRIPTION]) else {
            continue;
        };
        let mut source = row.clone();
        source[DESCRIPTION].truncate(found.get(0).unwrap().start());
        if all_day {
            if parse_date(&found[1])? >= parse_date(&found[2])? {
                return Err(invalid(INVALID_ROW));
            }
            source[START_DATE] = found[1].to_owned();
            source[END_DATE] = found[2].to_owned();
        } else {
            let start = NaiveDateTime::parse_from_str(&found[1], "%Y/%m/%d %H:%M")?;
            let end = NaiveDateTime::parse_from_str(&found[2], "%Y/%m/%d %H:%M")?;
            if start.date() >= end.date() {
                return Err(invalid(INVALID_ROW));
            }
            for (t, day, short, full) in [
                (start, START_DATE, START_24, START_TIME),
                (end, END_DATE, END_24, END_TIME),
            ] {
                source[day] = format_date(t.date());
                source[short] = t.format("%H:%M").to_string();
                source[full] = t.format("%H:%M:00").to_string();
            }
        }
        groups
            .entry(source)
            .or_default()
            .push(segment_key(row.clone())?);
    }
    for (source, mut parts) in groups {
        let mut expected = segment(std::slice::from_ref(&source))?
            .into_iter()
            .map(segment_key)
            .collect::<Result<Vec<_>>>()?;
        expected.sort_unstable();
        parts.sort_unstable();
        if parts != expected {
            return Err(invalid(
                "跨日分段不完整或內容與完整區間不符，未匯入；請使用完整 CSV。",
            ));
        }
        for part in parts {
            verified.insert(part, source.clone());
        }
    }
    Ok(verified)
}
