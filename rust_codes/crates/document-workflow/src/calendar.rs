use crate::{CalendarRow, END_TIME, INVALID_ROW, Result, invalid};
use chrono::{Datelike, NaiveDate};

pub(super) fn parse_date(value: &str) -> Result<NaiveDate> {
    let date = NaiveDate::parse_from_str(value, "%Y/%m/%d")?;
    if value.split('/').next().map(str::len) != Some(4) || !(1..=9999).contains(&date.year()) {
        return Err(invalid(INVALID_ROW));
    }
    Ok(date)
}

pub(super) fn format_date(date: NaiveDate) -> String {
    date.format("%Y/%m/%d").to_string()
}

fn parse_time(value: &str, has_seconds: bool, allow_24: bool) -> Result<u16> {
    let (ampm, time) = if let Some(rest) = value.strip_prefix("上午") {
        (Some(false), rest)
    } else if let Some(rest) = value.strip_prefix("下午") {
        (Some(true), rest)
    } else {
        (None, value)
    };
    let pieces = time.split(':').collect::<Vec<_>>();
    if pieces.len() != if has_seconds { 3 } else { 2 }
        || pieces.iter().any(|s| {
            s.is_empty()
                || s.len() > 2
                || !s.bytes().all(|c| c.is_ascii_digit())
                || (ampm.is_some() && s.len() != 2)
        })
    {
        return Err(invalid(INVALID_ROW));
    }
    let mut hour: u16 = pieces[0].parse()?;
    let minute: u16 = pieces[1].parse()?;
    if minute > 59 || (has_seconds && pieces[2].parse::<u16>()? != 0) {
        return Err(invalid(INVALID_ROW));
    }
    if allow_24 && (value == "24:00" || value == "上午24:00:00") {
        return Ok(1440);
    }
    if let Some(pm) = ampm {
        if !has_seconds || !(1..=12).contains(&hour) && !(pm && hour == 0) {
            return Err(invalid(INVALID_ROW));
        }
        hour = hour % 12 + if pm { 12 } else { 0 };
    } else if hour > 23 {
        return Err(invalid(INVALID_ROW));
    }
    Ok(hour * 60 + minute)
}

pub(super) fn clock(row: &CalendarRow, column: usize) -> Result<Option<u16>> {
    let end = column == END_TIME;
    let clock24 = &row[column + 1];
    let minutes24 = (!clock24.is_empty())
        .then(|| parse_time(clock24, false, end))
        .transpose()?;
    let clock12 = &row[column];
    if clock12.is_empty() {
        return Ok(minutes24);
    }
    let minutes = parse_time(&clock12.replace(' ', ""), true, end)?;
    if minutes24.is_some_and(|v| v != minutes) {
        return Err(invalid("CSV 的 12／24 小時制時間不一致，請先修正。"));
    }
    Ok(Some(minutes))
}

pub(super) fn display_clock(minutes: u16, native: bool) -> String {
    if minutes == 1440 {
        return "上午24:00:00".to_owned();
    }
    let hour = minutes / 60;
    let display = match hour {
        0 => 12,
        12 if native => 0,
        13.. => hour - 12,
        _ => hour,
    };
    format!(
        "{}{display:02}:{:02}:00",
        if hour < 12 { "上午" } else { "下午" },
        minutes % 60
    )
}
