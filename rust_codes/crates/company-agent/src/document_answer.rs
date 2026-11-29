//! Render an upload from its verified groups and currently available output receipts.
use serde_json::Value;
use std::collections::HashSet;

fn label(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            c if c.is_control() => out.push(' '),
            '\\' | '[' | ']' | '*' | '_' | '`' | '#' | '|' | '~' => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

pub fn render(report: &Value, available: &[Value]) -> Option<String> {
    let groups = report["groups"].as_array()?;
    let mut lines = vec![format!("已整理為 {} 組公文。", groups.len())];
    let mut linked = HashSet::new();
    let mut notes = HashSet::new();
    let link = |f: &Value| -> Option<String> {
        let id = uuid::Uuid::parse_str(f["id"].as_str()?).ok()?;
        let url = format!("/api/v1/files/{id}/content?attachment=true");
        if f["url"] != url {
            return None;
        }
        Some(format!("[{}]({url})", label(f["name"].as_str()?)))
    };
    for (i, g) in groups.iter().enumerate() {
        lines.push(format!(
            "### 公文組 {}：{}",
            i + 1,
            label(g["reference_number"].as_str()?)
        ));
        if let Some(subject) = g["subject"].as_str().filter(|s| !s.is_empty()) {
            lines.push(format!("主旨：{}", label(subject)));
        }
        let mut rows = Vec::new();
        for entry in g["files"].as_array()? {
            let Some(f) = available.iter().find(|f| f["id"] == entry["id"]) else {
                continue;
            };
            let Some(anchor) = link(f) else { continue };
            let format = match f["kind"].as_str() {
                Some("document_pdf") => "PDF",
                Some("document_docx") => "Word",
                _ => continue,
            };
            let part = entry["part"].as_str().unwrap_or_else(|| {
                if f["name"].as_str().is_some_and(|s| s.contains("_附件")) {
                    "附件"
                } else {
                    "主文"
                }
            });
            rows.push(format!("- {} {format}：{anchor}", label(part)));
            linked.insert(&f["id"]);
        }
        for related in g["related_letters"].as_array().into_iter().flatten() {
            if let Some(n) = groups
                .iter()
                .position(|other| other["reference_number"] == related["reference_number"])
            {
                rows.push(format!(
                    "- {}：對應公文組 {}（{}），可在該組下載。",
                    label(related["label"].as_str().unwrap_or("附件")),
                    n + 1,
                    label(related["reference_number"].as_str()?)
                ));
            }
        }
        for warning in g["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            rows.push(format!("- {}", label(warning)));
            notes.insert(warning);
        }
        if !rows.is_empty() {
            lines.push(rows.join("\n"));
        }
    }
    let mut csv = false;
    for f in available.iter().filter(|f| !linked.contains(&f["id"])) {
        if let Some(anchor) = link(f) {
            if f["kind"] == "calendar_csv" {
                csv = true;
                lines.push(format!(
                    "- CSV：{anchor}\n- [EIP 行事曆預覽／確認匯入](/eip?csv={})",
                    f["id"].as_str()?
                ));
            } else {
                lines.push(format!("- 下載：{anchor}"));
            }
        }
    }
    if !csv {
        lines.push(
            if report["calendar_exported"] == true
                || report["answer"]
                    .as_str()
                    .is_some_and(|s| s.contains("已匯出 "))
            {
                "行事曆 CSV 目前無法下載。"
            } else {
                "本批沒有已確認的行程，未產生 CSV。"
            }
            .into(),
        );
    }
    for warning in report["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if notes.insert(warning) {
            lines.push(label(warning));
        }
    }
    Some(lines.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn calendar_preview_requires_a_visible_csv_and_escapes_untrusted_labels() {
        let id = "d08d8dc2-0af4-481f-80a9-e32a3bc45163";
        let file = json!({"id":id,"kind":"calendar_csv","name":"檔案](url).csv","url":format!("/api/v1/files/{id}/content?attachment=true")});
        let report = json!({"groups":[{"reference_number":"文號","subject":"<b>","files":[]}],"calendar_exported":true});
        let visible = render(&report, &[file]).unwrap();
        assert!(visible.contains("&lt;b&gt;") && visible.contains(r"檔案\](url).csv"));
        assert!(visible.contains(&format!("/eip?csv={id}")));
        let removed = render(&report, &[]).unwrap();
        assert!(!removed.contains(id) && removed.contains("目前無法下載"));
    }
}
