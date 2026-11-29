//! Literal date evidence from a selected event's quoted passage and its own schedule captions.
use super::dates::{normalized, number};
use chrono::{Datelike, NaiveDate};
use fancy_regex::Regex as Lookaround;
#[cfg(feature = "python")]
use pyo3::prelude::*;
use regex::Regex;
use std::{collections::BTreeSet, sync::LazyLock};
use unicode_normalization::UnicodeNormalization;

static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:發文日期|收文日期|文件匣紀錄時間|列印時間)[\s\x1c-\x1f]*[:：]").unwrap()
});
static DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d").unwrap());
static PAREN: LazyLock<Lookaround> =
    LazyLock::new(|| Lookaround::new(r"(?<!\d)\((\d{2,4})\)[\s\x1c-\x1f]*年").unwrap());
static FULL: LazyLock<Lookaround> = LazyLock::new(|| {
    Lookaround::new(r"(?<!\d)(\d{2,4})[年/.-](\d{1,2})[月/.-](\d{1,2})(?:日|號)?(?!\d)").unwrap()
});
static MONTH_DAY: LazyLock<Lookaround> =
    LazyLock::new(|| Lookaround::new(r"(?<!\d)(\d{1,2})月(\d{1,2})(?:日|號)?(?!\d)").unwrap());
static CAPTION: LazyLock<Lookaround> = LazyLock::new(|| {
    Lookaround::new(r"(?<!\d)(\d{2,4})年[\s\x1c-\x1f]*\d{1,2}月(?:份)?[^\n。]{0,48}(?:預定)?(?:排程|行程表|時程表)").unwrap()
});
static TARGET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[0-9]{4}-[0-9]{2}-[0-9]{2}\z").unwrap());

fn numeric(token: &str) -> u32 {
    // The regex captures only 1-4 Unicode decimal digits.
    number(token).expect("captured decimal digits") as u32
}
fn year(token: &str) -> i32 {
    let n = numeric(token) as i32;
    if n < 1911 { n + 1911 } else { n }
}

#[cfg_attr(feature = "python", pyfunction)]
fn event_date_lines(lines: Vec<String>) -> String {
    let mut pending = false;
    let mut eligible = Vec::new();
    for line in lines {
        if HEADER.is_match(&line) {
            pending = !DIGIT.is_match(line.rsplit([':', '：']).next().unwrap_or_default());
        } else if pending && !line.trim_matches(super::dates::space).is_empty() {
            pending = false;
        } else {
            eligible.push(line);
        }
    }
    eligible.join("\n")
}

#[cfg_attr(feature = "python", pyfunction)]
fn literal_date_text(cleaned: &str) -> String {
    PAREN
        .replace_all(&normalized(cleaned), "${1}年")
        .into_owned()
}

#[cfg_attr(feature = "python", pyfunction)]
fn literal_date_target(value: &str) -> Option<(i32, u32, u32)> {
    if !TARGET.is_match(value) {
        return None;
    }
    let d = NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?;
    (d.year() > 0).then_some((d.year(), d.month(), d.day()))
}

type DateParts = (i32, u32, u32);
fn dates(text: &str) -> impl Iterator<Item = Result<DateParts, fancy_regex::Error>> + '_ {
    FULL.captures_iter(text).map(|result| {
        let m = result?;
        Ok((year(&m[1]), numeric(&m[2]), numeric(&m[3])))
    })
}
#[cfg(feature = "python")]
fn regex_error(e: fancy_regex::Error) -> PyErr {
    pyo3::exceptions::PyValueError::new_err(e.to_string())
}

#[cfg(feature = "python")]
#[pyfunction]
fn literal_date_matches(py: Python<'_>, target: DateParts, literal: &str) -> PyResult<bool> {
    py.allow_threads(|| {
        for hit in dates(literal) {
            if hit.map_err(regex_error)? == target {
                return Ok(true);
            }
        }
        Ok(false)
    })
}

#[cfg(feature = "python")]
#[pyfunction]
fn literal_source_dates(
    py: Python<'_>,
    literal: &str,
) -> PyResult<(BTreeSet<String>, Option<DateParts>)> {
    py.allow_threads(|| {
        let mut found = BTreeSet::new();
        for hit in dates(literal) {
            let (y, m, d) = hit.map_err(regex_error)?;
            let Some(day) = NaiveDate::from_ymd_opt(y, m, d) else {
                return Ok((found, Some((y, m, d))));
            };
            found.insert(day.to_string());
        }
        Ok((found, None))
    })
}

fn row_day(evidence: &str, month: u32, day: u32) -> crate::Result<bool> {
    for hit in MONTH_DAY.captures_iter(normalized(evidence).as_str()) {
        let m = hit?;
        if (numeric(&m[1]), numeric(&m[2])) == (month, day) {
            return Ok(true);
        }
    }
    Ok(false)
}
fn caption_years<'a>(sources: impl IntoIterator<Item = &'a str>) -> crate::Result<BTreeSet<i32>> {
    let mut years = BTreeSet::new();
    for source in sources {
        let folded: String = source.nfkc().collect();
        let text = PAREN.replace_all(&folded, "${1}年");
        for hit in CAPTION.captures_iter(text.as_ref()) {
            years.insert(year(&hit?[1]));
        }
    }
    Ok(years)
}
#[cfg(feature = "python")]
#[pyfunction]
fn schedule_row_day(evidence: &str, month: u32, day: u32) -> PyResult<bool> {
    row_day(evidence, month, day)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
}
#[cfg(feature = "python")]
#[pyfunction]
fn schedule_caption_years(py: Python<'_>, cleaned: Vec<String>) -> PyResult<BTreeSet<i32>> {
    py.allow_threads(|| {
        caption_years(cleaned.iter().map(String::as_str))
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
    })
}

pub(crate) fn supports(
    value: &str,
    cleaned_lines: Vec<String>,
    cleaned_sources: &[String],
) -> crate::Result<bool> {
    let Some(target) = literal_date_target(value) else {
        return Ok(false);
    };
    let eligible = event_date_lines(cleaned_lines);
    for hit in dates(&literal_date_text(&eligible)) {
        if hit? == target {
            return Ok(true);
        }
    }
    Ok(row_day(&eligible, target.1, target.2)?
        && caption_years(cleaned_sources.iter().map(String::as_str))? == BTreeSet::from([target.0]))
}
#[cfg(feature = "python")]
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(event_date_lines, m)?)?;
    m.add_function(wrap_pyfunction!(literal_date_text, m)?)?;
    m.add_function(wrap_pyfunction!(literal_date_target, m)?)?;
    m.add_function(wrap_pyfunction!(literal_date_matches, m)?)?;
    m.add_function(wrap_pyfunction!(literal_source_dates, m)?)?;
    m.add_function(wrap_pyfunction!(schedule_row_day, m)?)?;
    m.add_function(wrap_pyfunction!(schedule_caption_years, m)?)?;
    Ok(())
}

pub(crate) fn has_literal_event_day(cleaned: &str) -> crate::Result<bool> {
    let eligible = event_date_lines(cleaned.lines().map(str::to_owned).collect());
    let literal = literal_date_text(&eligible);
    let mut present = false;
    for hit in dates(&literal) {
        let (year, month, day) = hit?;
        if !(1..=9999).contains(&year) || NaiveDate::from_ymd_opt(year, month, day).is_none() {
            return Err(crate::invalid("日期或月份超出範圍。"));
        }
        present = true;
    }
    Ok(present)
}
