//! Native calendar CSV processing for the official document workflow.
//! The file format and EIP clock conventions match the Python calendar_csv adapter.
mod activity;
#[cfg(feature = "catalog")]
pub mod analysis_registry;
#[cfg(feature = "catalog")]
pub mod automatic;
#[cfg(feature = "catalog")]
pub mod bindings;
mod calendar;
#[cfg(any(feature = "discovery", all(feature = "catalog", feature = "python")))]
mod calendar_evidence;
#[cfg(feature = "catalog")]
pub mod calendar_journal;
#[cfg(all(feature = "discovery", feature = "semantic"))]
pub mod calendar_reconciliation;
#[cfg(all(feature = "semantic", feature = "catalog"))]
pub mod calendar_rows;
#[cfg(feature = "discovery")]
pub mod calendar_search;
#[cfg(feature = "discovery")]
pub mod calendar_supersession;
pub mod calendar_write;
#[cfg(feature = "catalog")]
pub mod catalog;
#[cfg(feature = "catalog")]
pub mod continuations;
#[cfg(feature = "semantic")]
pub mod dates;
#[cfg(feature = "discovery")]
pub mod discovery;
#[cfg(all(feature = "semantic", feature = "catalog"))]
pub mod document_policy;
pub mod grounding;
#[cfg(all(feature = "semantic", feature = "catalog"))]
pub mod group_analysis;
#[cfg(feature = "catalog")]
pub mod heif;
#[cfg(feature = "semantic")]
pub mod instruction_plan;
#[cfg(all(feature = "semantic", feature = "catalog"))]
pub mod interactive_batch;
mod intervals;
#[cfg(all(feature = "semantic", feature = "catalog"))]
mod long_source;
#[cfg(any(feature = "discovery", all(feature = "catalog", feature = "python")))]
mod managed_events;
#[cfg(feature = "catalog")]
pub mod manual;
#[cfg(any(
    all(feature = "discovery", feature = "semantic"),
    all(feature = "catalog", feature = "python")
))]
mod match_review;
#[cfg(feature = "semantic")]
mod model_transport;
pub mod ocr;
pub mod office;
pub mod photos;
#[cfg(feature = "semantic")]
mod preparation;
mod presentation;
pub use presentation::format_ai_title;
#[cfg(feature = "catalog")]
mod publish;
#[cfg(feature = "python")]
mod python;
#[cfg(feature = "catalog")]
pub mod receipt_store;
#[cfg(feature = "catalog")]
pub mod receipts;
#[cfg(feature = "python")]
mod reminder_assignment;
#[cfg(feature = "semantic")]
pub mod reminder_rows;
#[cfg(feature = "python")]
mod reminders;
#[cfg(any(
    all(feature = "discovery", feature = "semantic"),
    all(feature = "catalog", feature = "python")
))]
mod review_batch;
#[cfg(feature = "catalog")]
pub mod scheduler;
#[cfg(feature = "semantic")]
pub mod semantic_review;
#[cfg(feature = "semantic")]
pub mod source_clocks;
#[cfg(feature = "semantic")]
mod source_dates;
pub mod source_groups;
#[cfg(feature = "catalog")]
pub mod status;
#[cfg(feature = "catalog")]
pub mod upload_queue;
#[cfg(feature = "catalog")]
pub mod webui_outputs;
pub mod word;

use std::collections::HashSet;
use std::error::Error;
use std::io;
use std::str;

use calendar::{clock, display_clock, format_date, parse_date};
use csv::{QuoteStyle, ReaderBuilder, Terminator, WriterBuilder};
use intervals::{midnight_reminder, restore_midnight, segment, verify_generated_segments};
use presentation::{dedup_key, fit_subject};

pub type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
#[cfg(any(feature = "catalog", feature = "python"))]
pub(crate) fn tracking_enabled(owner: &str, identity: &str, configured: &str) -> bool {
    if owner.is_empty() || identity.is_empty() {
        return false;
    }
    let pair = format!("{owner}:{identity}");
    configured.split(',').any(|s| {
        s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')) == pair
    })
}
fn invalid(message: &str) -> Box<dyn Error + Send + Sync> {
    Box::new(io::Error::new(io::ErrorKind::InvalidData, message))
}

pub const HEADERS: [&str; 21] = [
    "Name",
    "Subject",
    "Start Date",
    "Start Time",
    "Start Time(24hr)",
    "End Date",
    "End Time",
    "End Time(24hr)",
    "Work Hour",
    "All day event",
    "Private",
    "Description",
    "Priority",
    "Categories",
    "Custom Field1",
    "Custom Field2",
    "Custom Field3",
    "Custom Field4",
    "Custom Field5",
    "Report Status",
    "Completed",
];
const TRANSLATION: [&str; 21] = [
    "姓名",
    "主旨",
    "開始日期",
    "開始時間",
    "開始時間(24hr)",
    "結束日期",
    "結束時間",
    "結束時間(24hr)",
    "工時",
    "全天",
    "私人",
    "說明",
    "優先順序",
    "類別",
    "自定欄位1",
    "自定欄位2",
    "自定欄位3",
    "自定欄位4",
    "自定欄位5",
    "回報狀況",
    "完成度",
];

const SUBJECT: usize = 1;
const START_DATE: usize = 2;
const START_TIME: usize = 3;
const START_24: usize = 4;
const END_DATE: usize = 5;
const END_TIME: usize = 6;
const END_24: usize = 7;
const WORK_HOUR: usize = 8;
const ALL_DAY: usize = 9;
const DESCRIPTION: usize = 11;
const REFERENCE: usize = 14;
const MIDNIGHT_HEADING: &str =
    "EIP 直接匯入相容提醒：本列以全天提醒匯入，原定時段請於匯入後在 EIP 修改。";
const LIMIT: usize = 100;
const INVALID_ROW: &str = "行事曆 CSV 欄位、日期或時間格式無效。";

pub type CalendarRow = [String; 21];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CsvFormat {
    Plain,
    NetaskUrlencodedV1,
}

fn decode(input: &[u8], format: CsvFormat) -> Result<String> {
    let input = input.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(input);
    let text = str::from_utf8(input)?;
    if format == CsvFormat::Plain {
        return Ok(text.to_owned());
    }
    // Decode once, only when the caller supplies the persisted format tag.
    let mut bytes = Vec::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        if input[index] == b'%' && index + 2 < input.len() {
            let hex = |c: u8| char::from(c).to_digit(16);
            if let (Some(hi), Some(lo)) = (hex(input[index + 1]), hex(input[index + 2])) {
                bytes.push((hi * 16 + lo) as u8);
                index += 3;
                continue;
            }
        }
        bytes.push(if input[index] == b'+' {
            b' '
        } else {
            input[index]
        });
        index += 1;
    }
    Ok(String::from_utf8(bytes)?)
}

/// Size of the decoded CSV file as returned by the workflow's decode_csv API.
pub fn decoded_csv_size(input: &[u8], format: CsvFormat) -> Result<usize> {
    match format {
        CsvFormat::Plain => Ok(input.len()),
        // Python's UTF-8-SIG encoder adds one BOM to the decoded text.
        CsvFormat::NetaskUrlencodedV1 => Ok(decode(input, format)?.len() + 3),
    }
}

fn write_rows(rows: &[CalendarRow], native: bool) -> Result<Vec<u8>> {
    let mut writer = WriterBuilder::new()
        .quote_style(QuoteStyle::Always)
        .terminator(Terminator::CRLF)
        .from_writer(Vec::new());
    writer.write_record(HEADERS)?;
    for row in rows {
        let mut row = row.clone();
        for column in [START_TIME, END_TIME] {
            row[column] =
                clock(&row, column)?.map_or_else(String::new, |m| display_clock(m, native));
        }
        writer.write_record(row)?;
    }
    let mut payload = vec![0xef, 0xbb, 0xbf];
    for byte in writer.into_inner()? {
        match (native, byte) {
            (true, b'%') => payload.extend(b"%25"),
            (true, b'+') => payload.extend(b"%2B"),
            _ => payload.push(byte),
        }
    }
    Ok(payload)
}

fn validate_duration(value: Option<u16>) -> Result<()> {
    if matches!(value, None | Some(60 | 120)) {
        Ok(())
    } else {
        Err(invalid("預留時間僅允許 60 或 120 分鐘。"))
    }
}

fn reserve_end(row: &mut CalendarRow, minutes: u16) -> Result<bool> {
    if row[ALL_DAY] != "假"
        || !row[END_TIME].is_empty()
        || !row[END_24].is_empty()
        || (!row[END_DATE].is_empty() && row[END_DATE] != row[START_DATE])
    {
        return Ok(false);
    }
    let Some(start_clock) = clock(row, START_TIME)? else {
        return Ok(false);
    };
    let start = parse_date(&row[START_DATE])?.and_hms_opt(0, 0, 0).unwrap();
    let end = start + chrono::Duration::minutes(i64::from(start_clock + minutes));
    row[END_DATE] = format_date(end.date());
    row[END_TIME] = end.format("%H:%M:00").to_string();
    row[END_24] = end.format("%H:%M").to_string();
    row[DESCRIPTION] = format!(
        "{}\n原文未載明結束時間；系統預留 {minutes} 分鐘，非公文載明的結束時間，可依實際安排調整。",
        row[DESCRIPTION].trim_end()
    );
    Ok(true)
}

/// Parse and validate the EIP template, returning normalized daily rows.
/// Generated segment sets must be complete and reproduce every original cell.
pub fn parse_csv(
    input: &[u8],
    format: CsvFormat,
    default_duration: Option<u16>,
) -> Result<Vec<CalendarRow>> {
    Ok(parse_with_origins(input, format, default_duration)?
        .into_iter()
        .map(|(row, _)| row)
        .collect())
}
/// Retain proven source intervals for ledger alias checks before any EIP write.
pub fn parse_with_origins(
    input: &[u8],
    format: CsvFormat,
    default_duration: Option<u16>,
) -> Result<Vec<(CalendarRow, Option<CalendarRow>)>> {
    validate_duration(default_duration)?;
    let text = decode(input, format)?;
    let mut reader = ReaderBuilder::new().from_reader(text.as_bytes());
    if !reader.headers()?.iter().eq(HEADERS) {
        return Err(invalid("EIP CSV 標頭不符。"));
    }
    let mut rows = Vec::new();
    for (index, record) in reader.records().enumerate() {
        let record = record?;
        if index == 0 && record.iter().eq(TRANSLATION) {
            continue;
        }
        if rows.len() >= LIMIT {
            return Err(invalid("行程數量超過 CSV 上限，請分批處理。"));
        }
        let mut row: CalendarRow = std::array::from_fn(|i| record[i].to_string());
        if row[SUBJECT].is_empty() || row.iter().any(|v| v.contains('\0')) {
            return Err(invalid(INVALID_ROW));
        }
        let start = parse_date(&row[START_DATE])?;
        let start_time = clock(&row, START_TIME)?;
        clock(&row, END_TIME)?;
        if let Some(minutes) = default_duration {
            reserve_end(&mut row, minutes)?;
        }
        let end = parse_date(&row[END_DATE])?;
        if end < start
            || !matches!(row[ALL_DAY].as_str(), "真" | "假")
            || (row[ALL_DAY] == "假" && (start_time.is_none() || clock(&row, END_TIME)?.is_none()))
        {
            return Err(invalid(INVALID_ROW));
        }
        row[START_DATE] = format_date(start);
        row[END_DATE] = format_date(end);
        fit_subject(&mut row)?;
        if format == CsvFormat::NetaskUrlencodedV1 {
            restore_midnight(&mut row)?;
        }
        rows.push(row);
    }
    if rows.is_empty() {
        return Err(invalid("CSV 沒有行程。"));
    }
    let verified = verify_generated_segments(&rows)?;
    let mut expanded = Vec::new();
    for row in rows {
        let origin = if row[START_DATE] != row[END_DATE] {
            Some(row.clone())
        } else if verified.is_empty() {
            None
        } else {
            verified.get(&intervals::segment_key(row.clone())?).cloned()
        };
        for part in segment(std::slice::from_ref(&row))? {
            if expanded.len() >= LIMIT {
                return Err(invalid("跨日分段後超過 EIP 單次 100 筆上限，請分批處理。"));
            }
            expanded.push((part, origin.clone()));
        }
    }
    Ok(expanded)
}

pub fn transport_csv(rows: &[CalendarRow]) -> Result<Vec<u8>> {
    write_rows(rows, false)
}

/// Export reviewed model-derived rows for a spreadsheet using the site's calendar policy.
pub fn export_reviewed_calendar(rows: &[CalendarRow]) -> Result<Vec<u8>> {
    let duration = std::env::var("EIP_CALENDAR_DEFAULT_DURATION_MINUTES")
        .unwrap_or_else(|_| "60".into())
        .parse()
        .map_err(|_| invalid("行事曆預留時間設定錯誤。"))?;
    let rows = rows
        .iter()
        .map(|row| {
            row.each_ref().map(|value| {
                if value
                    .trim_start_matches([' ', '\t', '\r', '\n'])
                    .starts_with(['=', '+', '-', '@'])
                {
                    format!("'{value}")
                } else {
                    value.clone()
                }
            })
        })
        .collect::<Vec<_>>();
    export_eip_csv(&rows, duration)
}

pub fn export_eip_csv(rows: &[CalendarRow], duration_minutes: u16) -> Result<Vec<u8>> {
    validate_duration(Some(duration_minutes))?;
    if rows.len() > LIMIT {
        return Err(invalid("行程數量超過 CSV 上限，請分批處理。"));
    }
    let mut seen = HashSet::new();
    let mut events = Vec::new();
    for row in rows {
        let mut row = row.clone();
        for col in [START_DATE, END_DATE] {
            if !row[col].is_empty() {
                row[col] = format_date(parse_date(&row[col])?);
            }
        }
        if reserve_end(&mut row, duration_minutes)? {
            row[WORK_HOUR] = (duration_minutes / 60).to_string();
            row[DESCRIPTION].push_str("\n匯入後請至 EIP 行事曆核對並修改實際起訖時間。");
        }
        fit_subject(&mut row)?;
        if row[DESCRIPTION].starts_with(MIDNIGHT_HEADING) {
            row[DESCRIPTION] = format!("原文內容：\n{}", row[DESCRIPTION]);
        }
        if seen.insert(dedup_key(&row)) {
            events.push(row);
        }
    }
    let mut parts = segment(&events)?;
    for row in &mut parts {
        midnight_reminder(row)?;
    }
    let bytes = write_rows(&parts, true)?;
    parse_csv(&bytes, CsvFormat::NetaskUrlencodedV1, None)?;
    Ok(bytes)
}

/// Convert a legacy plain CSV for direct upload through the EIP website.
pub fn prepare(input: &[u8], duration_minutes: u16) -> Result<(usize, Vec<u8>)> {
    let rows = parse_csv(input, CsvFormat::Plain, None)?;
    Ok((rows.len(), export_eip_csv(&rows, duration_minutes)?))
}
