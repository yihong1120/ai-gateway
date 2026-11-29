//! Select verbatim fragments only after every window is acknowledged against original line offsets.
use crate::{Result, group_analysis::Settings, invalid, source_groups};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::{
    collections::{BTreeMap, HashSet},
    future::Future,
    sync::LazyLock,
};

pub(crate) static PROMPT: &str = include_str!("scan_prompt.txt");
pub(crate) static SCHEMA: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("evidence_scan.json")).unwrap());
static SCAN: LazyLock<jsonschema::Validator> =
    LazyLock::new(|| jsonschema::draft202012::new(&SCHEMA).unwrap());
static DATES: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"\d{2,4}[年/.-]\d{1,2}[月/.-]\d{1,2}|文到|期限|取消|延期|翌日|次日|一週內")
        .unwrap()
});
#[derive(Serialize)]
struct Fragment<'a> {
    id: String,
    source_id: &'a str,
    line: usize,
    start: usize,
    end: usize,
    text: &'a str,
}
fn lines(source: &source_groups::Source) -> impl Iterator<Item = (usize, &str)> {
    source.lines.iter().enumerate().filter_map(|(idx, line)| {
        let n = idx + 1;
        let text = line.trim();
        (!text.is_empty()
            && !(source.structural_lines.contains(&n)
                && matches!(text, "<ocr-block>" | "</ocr-block>")))
        .then_some((n, line.as_str()))
    })
}
fn protected(sources: &[source_groups::Source], budget: usize) -> Result<HashSet<(&str, usize)>> {
    let mut protected = HashSet::new();
    for src in sources {
        let small = src
            .lines
            .iter()
            .map(|s| s.chars().count() + 1)
            .sum::<usize>()
            <= budget / 4;
        for (n, line) in lines(src) {
            if small {
                protected.insert((src.id.as_str(), n));
            } else if DATES.is_match(line) {
                for i in n.saturating_sub(3).max(1)..=(n + 3).min(src.lines.len()) {
                    protected.insert((&src.id, i));
                }
            }
        }
    }
    let size = sources
        .iter()
        .flat_map(|src| {
            lines(src)
                .filter(|(n, _)| protected.contains(&(src.id.as_str(), *n)))
                .map(|(_, s)| s.chars().count())
        })
        .sum::<usize>();
    if size > budget {
        return Err(invalid(
            "必要日期及前後文超過單次可保留的證據量，請分批處理。",
        ));
    }
    Ok(protected)
}
pub(crate) fn mandatory_fit(source: &source_groups::Source, budget: usize) -> bool {
    protected(std::slice::from_ref(source), budget).is_ok()
}
fn windows(sources: &[source_groups::Source], budget: usize) -> Result<Vec<Vec<Fragment<'_>>>> {
    if budget < 2000 {
        return Err(invalid("來源分段設定過小。"));
    }
    let mut windows = vec![];
    let mut window = vec![];
    let mut used = 0;
    for source in sources {
        for (line_number, line) in lines(source) {
            let mut rest = line;
            let mut start = 0;
            while !rest.is_empty() {
                let split = rest
                    .char_indices()
                    .nth(budget / 4)
                    .map_or(rest.len(), |(i, _)| i);
                let text = &rest[..split];
                let end = start + text.chars().count();
                let fragment = Fragment {
                    id: format!("{}:{line_number}:{start}:{end}", source.id),
                    source_id: &source.id,
                    line: line_number,
                    start,
                    end,
                    text,
                };
                let cost = serde_json::to_string(&fragment)?.chars().count() + 1;
                if cost > budget - 512 {
                    return Err(invalid("來源座標超過單次判讀上限，未截斷內容。"));
                }
                if !window.is_empty() && used + cost > budget - 512 {
                    windows.push(std::mem::take(&mut window));
                    used = 0;
                }
                window.push(fragment);
                used += cost;
                rest = &rest[split..];
                start = end;
            }
        }
    }
    if !window.is_empty() {
        windows.push(window);
    }
    Ok(windows)
}
pub(crate) fn acknowledge(response: &Value, ids: &[String]) -> Result<BTreeSet<usize>> {
    let bad = || invalid("未能核對整個來源分段的閱讀回條。");
    if !SCAN.is_valid(response)
        || response["uncertain"] != false
        || response["read_count"].as_u64() != Some(ids.len() as u64)
        || response["first_id"] != *ids.first().ok_or_else(bad)?
        || response["last_id"] != *ids.last().ok_or_else(bad)?
    {
        return Err(bad());
    }
    let mut picked = BTreeSet::new();
    let mut prior = 0usize;
    for span in response["keep_ranges"].as_array().ok_or_else(bad)? {
        let [left, right] = span.as_array().ok_or_else(bad)?.as_slice() else {
            return Err(bad());
        };
        let a = usize::try_from(left.as_u64().ok_or_else(bad)?)?;
        let b = usize::try_from(right.as_u64().ok_or_else(bad)?)?;
        if a <= prior || b < a || b > ids.len() {
            return Err(bad());
        }
        picked.extend(a - 1..b);
        prior = b;
    }
    Ok(picked)
}
pub(crate) async fn project<F, A>(
    sources: &[source_groups::Source],
    settings: &Settings,
    select: F,
) -> Result<Value>
where
    F: Fn(String, Vec<String>) -> A,
    A: Future<Output = Result<Value>>,
{
    let budget = settings.read.max_source_chars;
    let piece = settings.window_chars;
    let protected = protected(sources, budget)?;
    let windows = windows(sources, budget.min(piece))?;
    let count = windows.len();
    let mut kept: BTreeMap<&str, Vec<(usize, usize, usize, String)>> = BTreeMap::new();
    let mut chars = 0usize;
    for window in windows {
        let message=json!({"manifest":{"fragment_count":window.len(),"first_id":window.first().unwrap().id,"last_id":window.last().unwrap().id},"fragments":window}).to_string();
        let ids = window.iter().map(|f| f.id.clone()).collect::<Vec<_>>();
        let selection = select(message, ids.clone()).await?;
        let picked = acknowledge(&selection, &ids)?;
        for (index, fragment) in window.into_iter().enumerate() {
            if !picked.contains(&index) && !protected.contains(&(fragment.source_id, fragment.line))
            {
                continue;
            }
            chars += fragment.end - fragment.start;
            if chars > budget {
                return Err(invalid("逐字證據超過可完整判讀的範圍，請將公文分批處理。"));
            }
            let passages = kept.entry(fragment.source_id).or_default();
            if let Some((_, _, end, text)) = passages
                .last_mut()
                .filter(|(line, _, end, _)| *line == fragment.line && *end == fragment.start)
            {
                text.push_str(fragment.text);
                *end = fragment.end;
            } else {
                passages.push((
                    fragment.line,
                    fragment.start,
                    fragment.end,
                    fragment.text.to_owned(),
                ));
            }
        }
    }
    let mut view = vec![];
    for src in sources {
        let items = kept.remove(src.id.as_str()).unwrap_or_default();
        view.push(json!({"source_id":src.id,"name":format!("{}.pdf",src.id),"lines":items.iter().map(|(n,_,_,s)|json!([n,s])).collect::<Vec<_>>(),
            "fragment_offsets":items.iter().map(|(n,a,b,_)|json!([n,a,b])).collect::<Vec<_>>()}));
    }
    let body = json!({"sources":view,"source_reading":{"mode":"all_windows_read_verbatim_passages","windows":count,
        "notice":"已逐段閱讀所有可讀來源；以下為選取的逐字證據。行號及字元位置指向完整原文。"}});
    if body.to_string().chars().count() > budget * 2 + 4096 {
        return Err(invalid("來源座標與證據超過可核對範圍，請將公文分批處理。"));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: Vec<String>) -> source_groups::Source {
        source_groups::Source {
            id: "S1".into(),
            lines,
            structural_lines: HashSet::new(),
        }
    }
    #[test]
    fn every_unicode_character_and_offset_is_attested_once() {
        let original = "漢A😊".repeat(1600);
        let docs = [text(vec![String::new(), original.clone()])];
        let batches = windows(&docs, 2000).unwrap();
        assert!(batches.len() > 1);
        let mut collected = String::new();
        let mut next = 0;
        for window in batches {
            let ids = window.iter().map(|f| f.id.clone()).collect::<Vec<_>>();
            let proof = json!({"read_count":window.len(),"first_id":window[0].id,"last_id":window.last().unwrap().id,"uncertain":false,"keep_ranges":[[1,window.len()]]});
            assert_eq!(acknowledge(&proof, &ids).unwrap().len(), window.len());
            for (field, wrong) in [
                ("first_id", json!("S2:1:0:200")),
                ("read_count", json!(0)),
                ("uncertain", json!(true)),
                ("keep_ranges", json!([[1, 1], [1, 1]])),
            ] {
                let mut changed = proof.clone();
                changed[field] = wrong;
                assert!(acknowledge(&changed, &ids).is_err());
            }
            for fragment in window {
                assert_eq!((fragment.line, fragment.start), (2, next));
                assert_eq!(fragment.end - fragment.start, fragment.text.chars().count());
                collected.push_str(fragment.text);
                next = fragment.end;
            }
        }
        assert_eq!(collected, original);
    }
    #[test]
    fn protects_date_context_and_identifies_files_that_cannot_fit_before_charging() {
        let short = text(vec!["短附件".into()]);
        assert!(mandatory_fit(&short, 2000));
        let huge = text(vec!["2026/12/03".into(), "甲".repeat(2001)]);
        assert!(!mandatory_fit(&huge, 2000));
    }
}
