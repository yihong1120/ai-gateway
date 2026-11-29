//! Literal clocks used for validating dates and detecting incomplete schedules in an attachment.
use crate::{Result, semantic_review::Source};
use serde_json::{Value, json};
use std::collections::HashSet;
pub const CLOCK: &str = r"(上午|下午|中午|晚上|晚間|凌晨|早上)?([0-9]{1,2})(?:[:：]([0-9]{2})|[時點](?:([0-9]{1,2})分?|整)?)";
pub const RANGE: &str = r"(?:至|到|[~～－–—-])";
fn clocks(quote: &str) -> Result<Vec<(String, String)>> {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(CLOCK).unwrap());
    let mut values = Vec::new();
    let s = super::dates::normalized(&super::semantic_review::clean(quote, 0)?);
    let mut prior: Option<(usize, &str, (u32, u32))> = None;
    for cap in RE.captures_iter(&s) {
        let found = cap.get(0).unwrap();
        if s[found.end()..].starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let mut hour: u32 = cap[2].parse()?;
        let minute: u32 = cap
            .get(3)
            .or_else(|| cap.get(4))
            .map_or("0", |m| m.as_str())
            .parse()?;
        let inherited = prior.filter(|(end, _, _)| {
            hour < 12
                && cap.get(1).is_none()
                && matches!(
                    &s[*end..found.start()],
                    "至" | "到" | "~" | "～" | "-" | "－" | "–" | "—"
                )
        });
        let period = cap
            .get(1)
            .map(|m| m.as_str())
            .or_else(|| inherited.map(|v| v.1))
            .unwrap_or("");
        match period {
            "下午" | "晚上" | "晚間" if hour < 12 => hour += 12,
            "上午" | "凌晨" | "早上" if hour == 12 => hour = 0,
            "中午" if hour < 11 => hour += 12,
            _ => (),
        }
        if hour >= 24
            || minute >= 60
            || inherited.is_some_and(|(_, p, t)| !p.is_empty() && (hour, minute) < t)
        {
            prior = None;
            continue;
        }
        values.push((found.as_str().to_owned(), format!("{hour:02}:{minute:02}")));
        prior = Some((found.end(), period, (hour, minute)));
    }
    Ok(values)
}

pub fn clock_in(quote: &str, wanted: &str) -> Result<bool> {
    Ok(clocks(quote)?.iter().any(|(_, v)| v == wanted))
}

/// Missing clocks near an extracted event justify a single content correction.
pub(crate) fn uncovered(events: &Value, sources: &[Source]) -> Result<Vec<Value>> {
    let current = events
        .as_array()
        .into_iter()
        .flatten()
        .filter(|event| event["status"] == "current")
        .collect::<Vec<_>>();
    if current.is_empty() {
        return Ok(vec![]);
    }
    let mut known = HashSet::new();
    let mut nearby = vec![];
    for event in current {
        for field in ["start_time", "end_time"] {
            if let Some(value) = event[field].as_str() {
                known.insert(value);
            }
        }
        for field in [
            "start_date",
            "end_date",
            "start_time",
            "end_time",
            "relevance",
        ] {
            for span in event["evidence_spans"][field]
                .as_array()
                .into_iter()
                .flatten()
            {
                if let (Some(id), Some(start), Some(end)) = (
                    span["source_id"].as_str(),
                    span["start_line"].as_u64(),
                    span["end_line"].as_u64(),
                ) {
                    nearby.push((id, start.saturating_sub(6)..=end.saturating_add(6)));
                }
            }
        }
    }
    let mut missing = vec![];
    for source in sources {
        for (i, line) in source.lines.iter().enumerate() {
            let n = i as u64 + 1;
            if !known.is_empty()
                && !nearby
                    .iter()
                    .any(|(id, range)| *id == source.source_id && range.contains(&n))
            {
                continue;
            }
            for (token, value) in clocks(line)? {
                if !known.contains(value.as_str()) {
                    missing.push(
                        json!({"source_id":source.source_id,"line":n,"time":token,"text":line}),
                    );
                    if missing.len() == 12 {
                        return Ok(missing);
                    }
                }
            }
        }
    }
    Ok(missing)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_clocks_distinguish_periods_and_adjacent_ranges() {
        assert!(clock_in("會議下午二時（下午2時30分至3時）", "15:00").unwrap());
        assert!(!clock_in("下午2:30", "02:30").unwrap());
        assert!(clock_in("凌晨12點整", "00:00").unwrap());
        assert!(!clock_in("下午2點至1點", "13:00").unwrap());
    }
}
