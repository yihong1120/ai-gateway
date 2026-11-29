use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::io::{Read, Write};

// This trusted subprocess has no file selector and receives only already-authorized bytes.
pub fn run() -> Result<()> {
    let mut data = Vec::new();
    std::io::stdin()
        .lock()
        .take(30_000_001)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= 30_000_000, "oversized office input");
    let body: Value = serde_json::from_slice(&data)?;
    let args = &body["args"];
    let result = match body["operation"].as_str() {
        Some("word" | "spreadsheet") => {
            let word = body["operation"] == "word";
            let (tool, name) = if word {
                ("create_word", "document.docx")
            } else {
                ("create_spreadsheet", "workbook.xlsx")
            };
            let mut args = args.clone();
            args["name"] = json!(name);
            let bytes = company_agent::render_office(tool, &args)?;
            json!({"binary":STANDARD.encode(bytes)})
        }
        Some("extract") if matches!(args["suffix"].as_str(), Some(".docx" | ".pptx")) => {
            let bytes = STANDARD.decode(args["data"].as_str().context("missing input")?)?;
            let ext = args["suffix"]
                .as_str()
                .context("missing suffix")?
                .trim_start_matches('.');
            json!({"blocks":company_agent::office_reader::extract_paragraphs(&bytes,ext)?})
        }
        Some("extract") => {
            ensure!(
                matches!(args["suffix"].as_str(), Some(".txt" | ".md" | ".csv")),
                "unsupported extraction"
            );
            let bytes = STANDARD.decode(args["data"].as_str().context("missing file bytes")?)?;
            let utf8 = std::str::from_utf8(&bytes)?;
            let text = utf8.strip_prefix('\u{feff}').unwrap_or(utf8);
            let mut lines = Vec::new();
            let mut start = 0;
            let mut indices = text.char_indices().peekable();
            while let Some((i, c)) = indices.next() {
                if matches!(
                    c,
                    '\n' | '\r'
                        | '\u{b}'
                        | '\u{c}'
                        | '\u{1c}'
                        | '\u{1d}'
                        | '\u{1e}'
                        | '\u{85}'
                        | '\u{2028}'
                        | '\u{2029}'
                ) {
                    ensure!(lines.len() < 900_000, "oversized line count");
                    lines.push(
                        json!({"location":format!("line:{}",lines.len()+1),"text":&text[start..i]}),
                    );
                    start = i + c.len_utf8();
                    if c == '\r' && indices.peek().is_some_and(|(_, c)| *c == '\n') {
                        indices.next();
                        start += 1;
                    }
                }
            }
            if start < text.len() {
                lines.push(
                    json!({"location":format!("line:{}",lines.len()+1),"text":&text[start..]}),
                );
            }
            json!({"blocks":lines})
        }
        _ => bail!("unsupported native office operation"),
    };
    let bytes = serde_json::to_vec(&result)?;
    ensure!(bytes.len() <= 30_000_000, "oversized office result");
    std::io::stdout().lock().write_all(&bytes)?;
    Ok(())
}
