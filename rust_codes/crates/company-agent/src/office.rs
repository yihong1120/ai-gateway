use crate::Role;
use anyhow::{anyhow, bail, ensure, Context, Result};
use calamine::{Data, Reader, Xlsx};
use docx_rs::{Docx, Paragraph, Run, RunFonts};
use ppt_rs::generator::{create_pptx_with_content, SlideContent};
use rust_xlsxwriter::Workbook;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

struct Format {
    definition: Value,
    validator: jsonschema::Validator,
}
static FORMATS: OnceLock<BTreeMap<String, Format>> = OnceLock::new();

fn formats() -> &'static BTreeMap<String, Format> {
    FORMATS.get_or_init(|| {
        let tools: Vec<Value> =
            serde_json::from_str(include_str!("../office-tools.json")).expect("embedded schemas");
        tools
            .into_iter()
            .map(|definition| {
                let f = &definition["function"];
                let validator =
                    jsonschema::validator_for(&f["parameters"]).expect("checked-in tool schema");
                (
                    f["name"].as_str().unwrap().to_owned(),
                    Format {
                        definition,
                        validator,
                    },
                )
            })
            .collect()
    })
}

pub fn office_writer(name: &str) -> Option<&'static str> {
    match Path::new(name)
        .extension()?
        .to_str()?
        .to_ascii_lowercase()
        .as_str()
    {
        "docx" => Some("create_word"),
        "pptx" => Some("create_slides"),
        "xlsx" => Some("create_spreadsheet"),
        "txt" | "md" | "csv" => Some("create_text"),
        _ => None,
    }
}

#[derive(Default)]
pub struct OutputTargets(BTreeMap<String, PathBuf>);

impl OutputTargets {
    /// Authorize exactly one new destination and disclose only its leaf name to the model.
    pub fn add(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("invalid output filename")?;
        ensure!(
            office_writer(name).is_some()
                && name.chars().count() <= 180
                && !name.contains('\\')
                && !name.chars().any(char::is_control),
            "unsupported output filename"
        );
        ensure!(
            self.0.len() < 30 && !self.0.contains_key(name),
            "too many or duplicate output names"
        );
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()?;
        ensure!(
            parent.is_dir() && !path.try_exists()?,
            "output must be a new file in an existing directory"
        );
        self.0.insert(name.into(), parent.join(name));
        Ok(())
    }

    pub(crate) fn names(&self) -> Vec<&str> {
        self.0.keys().map(String::as_str).collect()
    }

    pub(crate) fn tools(&self, role: Role) -> Vec<Value> {
        if self.0.is_empty() {
            return vec![];
        }
        formats()
            .iter()
            .filter(|(name, _)| {
                if name.as_str() == "inspect_artifact" {
                    return matches!(
                        role,
                        Role::Document | Role::Data | Role::Engineering | Role::Reviewer
                    );
                }
                let permitted = match role {
                    Role::Document => matches!(
                        name.as_str(),
                        "create_word" | "create_slides" | "create_text"
                    ),
                    Role::Data => name.as_str() == "create_spreadsheet",
                    _ => false,
                };
                permitted && self.0.keys().any(|p| office_writer(p) == Some(name))
            })
            .map(|(_, f)| f.definition.clone())
            .collect()
    }
}

struct Artifact {
    name: String,
    sha: String,
    bytes: Arc<[u8]>,
}

#[derive(Default)]
pub(crate) struct Artifacts(Mutex<BTreeMap<String, Arc<Artifact>>>);

impl Artifacts {
    pub fn execute(&self, targets: &OutputTargets, tool: &str, args: &Value) -> Result<Value> {
        let f = formats().get(tool).context("unknown artifact tool")?;
        ensure!(
            f.validator.is_valid(args),
            "invalid artifact tool arguments"
        );
        if tool == "inspect_artifact" {
            let a = self
                .0
                .lock()
                .map_err(|_| anyhow!("artifact store unavailable"))?
                .get(args["artifact_id"].as_str().unwrap())
                .cloned()
                .context("artifact not found in this job")?;
            let start = args["start"].as_u64().unwrap_or(0) as usize;
            let limit = args["limit"].as_u64().unwrap_or(20) as usize;
            let mut result =
                inspect_office(&a.name, &a.bytes, start, limit, args["sheet"].as_str())?;
            result["name"] = json!(a.name);
            result["sha256"] = json!(a.sha);
            result["artifact_id"] = args["artifact_id"].clone();
            ensure!(
                result.to_string().len() <= 18000,
                "reading exceeds limit, reduce limit"
            );
            return Ok(result);
        }
        let name = args["name"].as_str().context("missing artifact filename")?;
        let path = targets
            .0
            .get(name)
            .context("output filename is not authorized")?;
        ensure!(
            office_writer(name) == Some(tool),
            "output format does not match tool"
        );
        let bytes = create(tool, args)?;
        ensure!(bytes.len() <= 20_000_000, "output exceeds 20 MB");
        inspect_office(name, &bytes, 0, 1, None)
            .context("generated file did not pass content inspection")?;
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let id = uuid::Uuid::new_v4().to_string();
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        file.write_all(&bytes)?;
        file.as_file_mut().sync_all()?;
        let mut artifacts = self
            .0
            .lock()
            .map_err(|_| anyhow!("artifact store unavailable"))?;
        file.persist_noclobber(path)
            .map_err(|_| anyhow!("could not create new authorized output"))?;
        artifacts.insert(
            id.clone(),
            Arc::new(Artifact {
                name: name.into(),
                sha: sha.clone(),
                bytes: bytes.into(),
            }),
        );
        Ok(json!({"id":id,"name":name,"sha256":sha}))
    }
}

/// Render a validated, in-memory artifact for the owner-scoped graph executor.
pub fn render_office(tool: &str, args: &Value) -> Result<Vec<u8>> {
    let format = formats().get(tool).context("unknown rendering tool")?;
    ensure!(
        office_writer(args["name"].as_str().unwrap_or_default()) == Some(tool)
            && format.validator.is_valid(args),
        "invalid artifact arguments"
    );
    create(tool, args)
}

fn create(tool: &str, args: &Value) -> Result<Vec<u8>> {
    match tool {
        "create_text" => Ok(args["content"].as_str().unwrap().as_bytes().to_vec()),
        "create_word" => {
            let mut doc = Docx::new()
                .default_fonts(
                    RunFonts::new()
                        .ascii("DFKai-SB")
                        .hi_ansi("DFKai-SB")
                        .east_asia("DFKai-SB"),
                )
                .default_size(24)
                .add_paragraph(
                    Paragraph::new()
                        .style("Title")
                        .add_run(Run::new().add_text(args["title"].as_str().unwrap())),
                );
            for p in args["paragraphs"].as_array().unwrap() {
                let mut para =
                    Paragraph::new().add_run(Run::new().add_text(p["text"].as_str().unwrap()));
                if p["heading"] == true {
                    para = para.style("Heading1");
                }
                doc = doc.add_paragraph(para);
            }
            let mut cursor = Cursor::new(vec![]);
            doc.build().pack(&mut cursor)?;
            Ok(cursor.into_inner())
        }
        "create_slides" => {
            let mut slides = vec![];
            for s in args["slides"].as_array().unwrap() {
                let mut slide = SlideContent::new(s["title"].as_str().unwrap());
                for b in s["bullets"].as_array().unwrap() {
                    let line = b.as_str().unwrap();
                    ensure!(
                        line.chars().count() <= 100,
                        "slide bullet exceeds 100 characters"
                    );
                    slide = slide.add_bullet(line);
                }
                slides.push(slide);
            }
            create_pptx_with_content(args["name"].as_str().unwrap(), slides)
                .map_err(|e| anyhow!("{e}"))
        }
        "create_spreadsheet" => {
            let mut book = Workbook::new();
            populate_workbook(&mut book, args)?;
            Ok(book.save_to_buffer()?)
        }
        _ => bail!("unknown creation tool"),
    }
}

pub(crate) fn populate_workbook(book: &mut Workbook, args: &Value) -> Result<()> {
    let mut count = 0;
    let mut chars = 0;
    for s in args["sheets"].as_array().unwrap() {
        let sheet = book.add_worksheet();
        sheet.set_name(s["name"].as_str().unwrap())?;
        for (r, row) in s["rows"].as_array().unwrap().iter().enumerate() {
            let cells = row.as_array().unwrap();
            count += cells.len();
            ensure!(count <= 50_000, "workbook exceeds 50000 cells");
            for (c, v) in cells.iter().enumerate() {
                let (r, c) = (r as u32, c as u16);
                match v {
                    Value::String(text) => {
                        chars += text.chars().count();
                        ensure!(chars <= 1_000_000, "workbook text exceeds limit");
                        sheet.write_string(r, c, text)?;
                    }
                    Value::Bool(b) => {
                        sheet.write_boolean(r, c, *b)?;
                    }
                    Value::Number(n) => {
                        sheet.write_number(r, c, n.as_f64().context("invalid number")?)?;
                    }
                    Value::Null => {}
                    _ => bail!("unsupported spreadsheet value"),
                }
            }
        }
    }
    Ok(())
}

pub fn inspect_office(
    name: &str,
    bytes: &[u8],
    start: usize,
    limit: usize,
    sheet: Option<&str>,
) -> Result<Value> {
    if office_writer(name) == Some("create_spreadsheet") {
        let mut book = Xlsx::new(Cursor::new(bytes))?;
        let names = book.sheet_names();
        let selected = sheet
            .or_else(|| names.first().map(String::as_str))
            .context("workbook has no sheets")?;
        ensure!(names.iter().any(|s| s == selected), "unknown sheet");
        let data = book.worksheet_range(selected)?;
        let end = data.end().map_or(1, |(r, _)| r as usize + 1);
        let cols = data.end().map_or(1, |(_, c)| c as usize + 1);
        let mut rows = vec![];
        for r in start..end.min(start.saturating_add(limit)) {
            let mut cells = vec![];
            for c in 0..cols {
                let value = match data.get_value((r as u32, c as u32)) {
                    Some(Data::Bool(v)) => json!(v),
                    Some(Data::Float(v)) => json!(v),
                    Some(Data::Int(v)) => json!(v),
                    None | Some(Data::Empty) => Value::Null,
                    Some(v) => json!(v.to_string()),
                };
                cells.push(json!({"column":c+1,"value":value}));
            }
            rows.push(json!({"row":r+1,"cells":cells}));
        }
        let next = start.saturating_add(rows.len());
        return Ok(
            json!({"spreadsheet":{"sheet":selected,"sheets":names,"rows":rows,"next_row":(next<end).then_some(next+1)}}),
        );
    }
    let blocks: Vec<Value> = match office_writer(name) {
        Some("create_word") => {
            let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
            let mut text = String::new();
            archive
                .by_name("word/document.xml")?
                .read_to_string(&mut text)?;
            let doc = roxmltree::Document::parse(&text)?;
            doc.descendants()
                .filter(|n| n.is_element() && n.tag_name().name() == "p")
                .enumerate()
                .map(|(i, p)| {
                    let text: String = p
                        .descendants()
                        .filter(|n| n.is_element() && n.tag_name().name() == "t")
                        .filter_map(|n| n.text())
                        .collect();
                    json!({"location":format!("paragraph:{}",i+1),"text":text})
                })
                .collect()
        }
        Some("create_slides") => {
            let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
            let mut result = vec![];
            for i in 1..=30 {
                let Ok(mut slide) = archive.by_name(&format!("ppt/slides/slide{i}.xml")) else {
                    break;
                };
                let mut text = String::new();
                slide.read_to_string(&mut text)?;
                let doc = roxmltree::Document::parse(&text)?;
                let text = doc
                    .descendants()
                    .filter(|n| n.is_element() && n.tag_name().name() == "t")
                    .filter_map(|n| n.text())
                    .collect::<Vec<_>>()
                    .join("\n");
                result.push(json!({"location":format!("slide:{i}"),"text":text}));
            }
            ensure!(!result.is_empty(), "slide package has no slides");
            result
        }
        _ => std::str::from_utf8(bytes)?
            .lines()
            .enumerate()
            .map(|(i, text)| json!({"location":format!("line:{}",i+1),"text":text}))
            .collect(),
    };
    let total = blocks.len();
    let rows: Vec<_> = blocks.into_iter().skip(start).take(limit).collect();
    let next = start.saturating_add(rows.len());
    Ok(
        json!({"blocks":rows,"total_blocks":total,"next_start":(next<total).then_some(next),"notice":"僅讀取草稿文字或數值。"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn create_formats_reopen_inspect_and_preserve_existing_content() {
        let dir = tempfile::tempdir().unwrap();
        let mut targets = OutputTargets::default();
        let cases = [
            (
                "create_word",
                "brief.docx",
                json!({"name":"brief.docx","title":"開會","paragraphs":[{"text":"Project A"}]}),
            ),
            (
                "create_slides",
                "brief.pptx",
                json!({"name":"brief.pptx","slides":[{"title":"Project A","bullets":["行事曆"]}]}),
            ),
            (
                "create_spreadsheet",
                "brief.xlsx",
                json!({"name":"brief.xlsx","sheets":[{"name":"統計","rows":[["Project A","=1+1",true,3]]}]}),
            ),
            (
                "create_text",
                "brief.txt",
                json!({"name":"brief.txt","content":"Project A"}),
            ),
        ];
        let artifacts = Artifacts::default();
        for (tool, name, args) in &cases {
            targets.add(dir.path().join(name)).unwrap();
            let receipt = artifacts.execute(&targets, tool, args).unwrap();
            let read = artifacts
                .execute(
                    &targets,
                    "inspect_artifact",
                    &json!({"artifact_id":receipt["id"]}),
                )
                .unwrap();
            assert!(read.to_string().contains("Project A"), "{read}");
            assert_eq!(
                format!(
                    "{:x}",
                    Sha256::digest(std::fs::read(dir.path().join(name)).unwrap())
                ),
                receipt["sha256"]
            );
            assert!(artifacts.execute(&targets, tool, args).is_err());
            if *tool == "create_spreadsheet" {
                assert_eq!(read["spreadsheet"]["rows"][0]["cells"][1]["value"], "=1+1");
            }
        }
        assert!(artifacts
            .execute(
                &targets,
                "create_text",
                &json!({"name":"unrequested.md","content":"a"})
            )
            .is_err());
        assert!(Artifacts::default()
            .execute(
                &targets,
                "inspect_artifact",
                &json!({"artifact_id":"unknown"})
            )
            .is_err());
    }
}
