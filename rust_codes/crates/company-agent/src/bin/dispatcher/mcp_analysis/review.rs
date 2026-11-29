//! A reading belongs to one complete PDF whose digest matched before extraction and on delivery.
use document_workflow::semantic_review::Source;
use serde_json::{json, Value};

pub(super) fn proof(src: &Source, sha: &str) -> Option<Value> {
    let mut page = 0usize;
    let mut seen = 0usize;
    let mut blocks = Vec::new();
    for (idx, line) in src.lines.iter().enumerate() {
        let n = idx + 1;
        if src.structural_lines.contains(&n) {
            if let Some(raw) = line
                .strip_prefix("<page index=\"")
                .and_then(|v| v.strip_suffix("\">"))
            {
                let next = raw.parse::<usize>().ok()?;
                if page != 0 || next != seen + 1 {
                    return None;
                }
                seen = next;
                page = next;
            } else if line == "</page>" {
                if page == 0 {
                    return None;
                }
                page = 0;
            }
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        if page == 0 {
            return None;
        }
        let mut rest = line.as_str();
        let mut offset = 0;
        while !rest.is_empty() {
            let end = rest.char_indices().nth(1600).map_or(rest.len(), |(i, _)| i);
            let (part, tail) = rest.split_at(end);
            blocks.push(
                json!({"location":format!("page:{page} line:{n} char:{offset}"),"text":part}),
            );
            offset += part.chars().count();
            rest = tail;
        }
    }
    if page != 0 || blocks.is_empty() || blocks.len() > 15000 {
        return None;
    }
    Some(json!({"sha256":sha,"source_id":src.source_id,"pages":seen,"blocks":blocks}))
}

#[test]
fn reads_only_real_page_markers_and_retains_unicode_offsets() {
    let mut src = Source {
        source_id: "S2".into(),
        lines: vec![
            "<page index=\"1\">".into(),
            "甲".repeat(1601),
            "</page>".into(),
            "<page index=\"2\">".into(),
            "<page index=\"8\">".into(),
            "</page>".into(),
        ],
        structural_lines: [1, 3, 4, 6].into_iter().collect(),
    };
    let saved = proof(&src, "file-digest").unwrap();
    assert_eq!(saved["pages"], 2);
    assert_eq!(
        saved["blocks"][1],
        json!({"location":"page:1 line:2 char:1600","text":"甲"})
    );
    assert_eq!(
        saved["blocks"][2],
        json!({"location":"page:2 line:5 char:0","text":"<page index=\"8\">"})
    );
    src.structural_lines.insert(5);
    assert!(proof(&src, "file-digest").is_none());
}
