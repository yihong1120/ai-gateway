//! The PostgreSQL job owns every plan, producer claim, draft and validation receipt.
use super::{Engine, Input};
#[path = "office_evidence.rs"]
mod evidence;
#[path = "workbook_plan.rs"]
mod workbook;
use anyhow::{ensure, Context, Result};
use calamine::{Data, Reader, Xlsx};
use company_agent::Role;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::{collections::HashSet, io::Cursor, path::Path};
use uuid::Uuid;

fn ext(n: &str) -> &str {
    Path::new(n)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
}
pub(super) fn output_name(n: &str) -> bool {
    !n.is_empty()
        && n.trim() == n
        && n.chars().count() <= 180
        && !n.contains(['/', '\\'])
        && !n.chars().any(char::is_control)
        && matches!(
            ext(n).to_ascii_lowercase().as_str(),
            "xlsx" | "docx" | "pptx" | "txt" | "csv" | "md" | "dxf"
        )
}
pub(super) fn office_writer_tool(name: &str) -> bool {
    matches!(
        name,
        "create_word"
            | "create_spreadsheet"
            | "create_spreadsheet_report"
            | "create_text"
            | "create_slides"
            | "edit_spreadsheet"
            | "edit_text_run"
            | "edit_artifact_text_run"
    )
}
pub(super) fn producer(role: Role, n: &str) -> bool {
    match ext(n).to_ascii_lowercase().as_str() {
        "xlsx" => matches!(role, Role::Coordinator | Role::Data),
        "docx" | "pptx" | "txt" | "csv" | "md" => {
            matches!(role, Role::Coordinator | Role::Document)
        }
        "dxf" => matches!(role, Role::Coordinator | Role::Engineering),
        _ => false,
    }
}
fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn new_plan(input: &Value, instruction: &str) -> Result<Value> {
    let (keys, statistics) = evidence::requirements(input)?;
    let mut names = HashSet::new();
    let mut files = vec![];
    for file in list(input, "files") {
        let n = file["name"].as_str().context("缺少檔名。")?;
        ensure!(
            output_name(n) && names.insert(n.to_lowercase()),
            "檔案類型不支援或檔名重複。"
        );
        ensure!(
            file["base_source"].is_null() || ext(n).eq_ignore_ascii_case("xlsx"),
            "原簿保留與修訂需要完整原檔驗證。"
        );
        let sheets = list(file, "sheet_names");
        let cells = list(file, "cells");
        let texts = list(file, "texts");
        if ext(n).eq_ignore_ascii_case("dxf") {
            ensure!(
                sheets.is_empty() && cells.is_empty() && texts.is_empty(),
                "DXF 應依其圖元檢驗。"
            );
        }
        if !n.to_lowercase().ends_with(".xlsx") {
            ensure!(
                !n.to_lowercase().ends_with(".dxf") || texts.is_empty(),
                "CAD 驗收只接受圖元檢查。"
            );
            ensure!(
                sheets.is_empty() && cells.is_empty(),
                "文件規格只接受文字要求。"
            );
        } else {
            ensure!(texts.is_empty(), "試算表規格只接受工作表及儲存格。");
        }
        let mut positions = HashSet::new();
        for c in cells {
            ensure!(
                (c["formula"] != true
                    || c["statistic"].is_null()
                        && c["expected"].as_str().is_some_and(|v| v.starts_with('=')))
                    && (c["statistic"].is_null()
                        || c["expected"].is_null()
                            && c["statistic"]["key"]
                                .as_str()
                                .is_some_and(|k| keys.contains(k))),
                "統計與公式不能以新建的常值代替。"
            );
            ensure!(
                positions.insert((c["sheet"].as_str(), c["cell"].as_str())),
                "儲存格規格重複。"
            );
        }
        for t in texts {
            let value = t["text"].as_str().context("缺少指定文字。")?;
            ensure!(
                if t["statistic"].is_null() {
                    !value.contains("{value}")
                        || value.contains("{{value}}") && instruction.contains("{value}")
                } else {
                    t["statistic"]["key"]
                        .as_str()
                        .is_some_and(|k| keys.contains(k))
                        && value.matches("{value}").count() == 1
                        && !value.contains("{{value}}")
                },
                "統計驗收需實際來源憑據。"
            );
        }
        files.push(
            json!({"name":n,"sheet_names":sheets,"cells":cells,"texts":texts,"base_source":file["base_source"]}),
        );
    }
    ensure!(
        !instruction.contains("revise_artifact"),
        "請使用已支援的修訂工具。"
    );
    enforce_explicit(instruction, &files)?;
    Ok(json!({"statistics":statistics,"files":files}))
}
/// Pull only filenames scoped by an explicit output verb. Quoted prose may itself contain
/// verbs or filenames and must be skipped as a whole.
pub(super) fn required_outputs(instruction: &str) -> Vec<String> {
    static TOKENS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
        r"(?i)(?P<verb>另交|補交|另製|製作|輸出|交付|產出|另存|建立|參考|來源|讀取|讀回|讀|依據|根據|比對|比較|\b(?:create|generate|deliver|export|write|produce|read|inspect|compare|using)\b)|「(?P<corner>[^」/\\\n]+?[.](?:xlsx|docx|txt|pptx|md|csv|dxf))」|『(?P<double>[^』/\\\n]+?[.](?:xlsx|docx|txt|pptx|md|csv|dxf))』|`(?P<tick>[^`/\\\n]+?[.](?:xlsx|docx|txt|pptx|md|csv|dxf))`|(?P<quote>「[^」\n]*」|『[^』\n]*』|`[^`\n]*`)|(?P<name>[a-z0-9_][-a-z0-9_.]*?[.](?:xlsx|docx|txt|pptx|md|csv|dxf))"
    ).expect("output directives")
    });
    let mut names = vec![];
    for clause in instruction.split(['。', '\n']) {
        let mut output = false;
        for c in TOKENS.captures_iter(clause) {
            if let Some(verb) = c.name("verb") {
                output = matches!(
                    verb.as_str().to_lowercase().as_str(),
                    "另交"
                        | "補交"
                        | "另製"
                        | "製作"
                        | "輸出"
                        | "交付"
                        | "產出"
                        | "另存"
                        | "建立"
                        | "create"
                        | "generate"
                        | "deliver"
                        | "export"
                        | "write"
                        | "produce"
                ) && ![
                    "不要", "不必", "無需", "禁止", "勿", "不", "do not ", "don't ",
                ]
                .iter()
                .any(|n| clause[..verb.start()].to_lowercase().ends_with(n));
            } else if output {
                if let Some(n) = ["name", "corner", "double", "tick"]
                    .iter()
                    .find_map(|k| c.name(k))
                {
                    let suffix = &clause[c.get(0).unwrap().end()..];
                    if c.name("name").is_some()
                        && suffix
                            .starts_with(|v: char| v.is_ascii_alphanumeric() || "_.-".contains(v))
                    {
                        continue;
                    }
                    if !names.iter().any(|name| name == n.as_str()) {
                        names.push(n.as_str().to_owned());
                    }
                }
            }
        }
    }
    names
}
fn required_edit(instruction: &str, output: &str, tool: &str) -> bool {
    if !instruction.contains(tool) {
        return false;
    }
    let mut named = Vec::new();
    for segment in instruction.split(['。', '\n']) {
        if let Some((_, tail)) = segment.split_once(tool) {
            let mut targets = required_outputs(tail);
            if targets.is_empty() && tail.contains(output) {
                targets.push(output.to_owned());
            }
            named.extend(targets);
        }
    }
    named.is_empty() || named.iter().any(|n| n == output)
}
fn enforce_explicit(instruction: &str, files: &[Value]) -> Result<()> {
    for name in required_outputs(instruction) {
        ensure!(
            files.iter().any(|f| f["name"] == name),
            "交付計畫缺少明確指定的檔名。"
        );
    }
    let sheets = regex::Regex::new(r"「([^」]{1,31})」(?:工作)?表")?;
    let cells = regex::Regex::new(
        r"(?:^|[^A-Z0-9])([A-Z]{1,2}[1-9][0-9]{0,3})\s*[=＝]\s*([^/／、，,；;。\s）)]+)",
    )?;
    for clause in instruction.split(['。', '\n']) {
        for f in files {
            let Some(n) = f["name"]
                .as_str()
                .filter(|n| ext(n).eq_ignore_ascii_case("xlsx"))
            else {
                continue;
            };
            let Some((_, tail)) = clause.split_once(n) else {
                continue;
            };
            let Some(sheet) = sheets.captures(tail) else {
                continue;
            };
            let assignments = cells
                .captures_iter(tail)
                .map(|c| (c[1].to_owned(), c[2].to_owned()))
                .collect::<Vec<_>>();
            let rules = list(f, "cells");
            let sheet = &sheet[1];
            let rule_for = |cell: &str| {
                rules
                    .iter()
                    .find(|r| r["sheet"] == sheet && r["cell"] == cell)
            };
            let metric = |s: &str| match s {
                "合計" | "總和" => Some("sum"),
                "筆數" => Some("count"),
                "平均" => Some("mean"),
                "最小" => Some("min"),
                "最大" => Some("max"),
                _ => None,
            };
            let aligned = regex::Regex::new(
                r"(?:^|[^A-Z0-9])([A-Z]{1,2})([1-9][0-9]{0,3}):([A-Z]{1,2})([1-9][0-9]{0,3})\s*依序填(?:入)?對應的(?:真實)?(?:工具|統計|計算)數值",
            )?;
            for cap in aligned.captures_iter(tail) {
                let first = cap[2].parse::<u32>()?;
                let last = cap[4].parse::<u32>()?;
                if cap[1] != cap[3] || last < first || last - first > 99 {
                    continue;
                }
                for row in first..=last {
                    let label = assignments
                        .iter()
                        .filter_map(|(address, label)| {
                            let (_, number) =
                                address.split_at(address.find(|c: char| c.is_ascii_digit())?);
                            (number.parse::<u32>().ok() == Some(row))
                                .then(|| metric(label).map(|m| (address, label, m)))?
                        })
                        .collect::<Vec<_>>();
                    if let [(address, label, metric)] = label.as_slice() {
                        let destination = format!("{}{row}", &cap[1]);
                        if *address == &destination {
                            continue;
                        }
                        ensure!(
                            rule_for(address).is_some_and(|r| r["statistic"].is_null()
                                && r["expected"].as_str() == Some(label.as_str()))
                                && rule_for(&destination)
                                    .is_some_and(|r| r["statistic"]["metric"] == *metric),
                            "列標籤與相鄰統計數值需對應相同項目。"
                        );
                    }
                }
            }
            for (address, value) in &assignments {
                let rule = rule_for(address).context("交付計畫漏列指定的儲存格。")?;
                if let Some(m) = value.strip_suffix('值').and_then(metric) {
                    ensure!(rule["statistic"]["metric"] == m, "明確指定的統計項目不符。");
                    continue;
                }
                let pairs = [
                    ('「', '」'),
                    ('『', '』'),
                    ('`', '`'),
                    ('"', '"'),
                    ('\'', '\''),
                ];
                let text = pairs
                    .iter()
                    .find_map(|(a, b)| value.strip_prefix(*a)?.strip_suffix(*b))
                    .or_else(|| {
                        assignments
                            .iter()
                            .any(|(_, v)| v.strip_suffix('值') == Some(value))
                            .then_some(value.as_str())
                    });
                if let Some(text) = text {
                    ensure!(
                        rule["statistic"].is_null() && rule["expected"].as_str() == Some(text),
                        "指定儲存格應保留原文字標籤。"
                    );
                } else if let Ok(n) = value.parse::<f64>() {
                    ensure!(
                        rule["statistic"].is_null() && rule["expected"].as_f64() == Some(n),
                        "指定儲存格應保留數值與型別。"
                    );
                }
            }
        }
    }
    Ok(())
}
fn coordinate(cell: &str) -> Result<(u32, u32)> {
    let i = cell
        .find(|c: char| c.is_ascii_digit())
        .context("無效儲存格。")?;
    let mut col = 0u32;
    for c in cell[..i].bytes() {
        ensure!(c.is_ascii_uppercase(), "無效欄位。");
        col = col.checked_mul(26).context("無效欄位。")? + u32::from(c - b'A' + 1);
    }
    let row: u32 = cell[i..].parse()?;
    ensure!(col > 0 && row > 0, "無效儲存格。");
    Ok((row - 1, col - 1))
}
fn validate(n: &str, bytes: &[u8], spec: &Value, evidence: &evidence::Evidence) -> Result<Value> {
    let mut checks = vec![];
    if !n.to_lowercase().ends_with(".xlsx") {
        let suffix = ext(n).to_lowercase();
        let text = if matches!(suffix.as_str(), "docx" | "pptx") {
            let blocks = company_agent::office_reader::extract_paragraphs(bytes, &suffix)?;
            blocks
                .iter()
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            std::str::from_utf8(bytes)?.to_owned()
        };
        ensure!(!text.trim().is_empty(), "文件沒有可讀內容。");
        for expected in list(spec, "texts") {
            let template = expected["text"].as_str().context("缺少文字要求。")?;
            if expected["statistic"].is_null() {
                let literal = template.replace("{{value}}", "{value}");
                ensure!(
                    text.lines().any(|line| line.contains(&literal)),
                    "文件缺少指定文字。"
                );
                checks.push(json!({"text":literal}));
            } else {
                let statistic = evidence::metric(&expected["statistic"], evidence)?;
                let mut ok = false;
                for line in text.lines() {
                    if evidence::matches_text(template, statistic, line)? {
                        ok = true;
                        break;
                    }
                }
                ensure!(ok, "文件內容與指定統計不符。");
                checks.push(
                    json!({"text":template,"value":statistic,"statistic":expected["statistic"]}),
                );
            }
        }
    } else {
        let mut book = Xlsx::new(Cursor::new(bytes))?;
        let sheets = list(spec, "sheet_names");
        if !sheets.is_empty() {
            ensure!(
                json!(book.sheet_names()) == json!(sheets),
                "工作表名稱或順序不符。"
            );
        }
        for c in list(spec, "cells") {
            let sheet = c["sheet"].as_str().context("缺少工作表。")?;
            let pos = coordinate(c["cell"].as_str().context("缺少儲存格。")?)?;
            let formula = book
                .worksheet_formula(sheet)?
                .get_value(pos)
                .filter(|s| !s.is_empty())
                .cloned();
            if c["formula"] == true {
                let formula = formula.context("指定儲存格缺少公式。")?;
                ensure!(c["expected"] == format!("={formula}"), "原始公式不符。");
                checks.push(json!({"sheet":sheet,"cell":c["cell"],"formula":c["expected"]}));
                continue;
            }
            let cells = book.worksheet_range(sheet)?;
            let value = match cells.get_value(pos) {
                Some(Data::Int(i)) => json!(i),
                Some(Data::Float(f)) => json!(f),
                Some(Data::String(s)) => json!(s),
                Some(Data::Bool(b)) => json!(b),
                None | Some(Data::Empty) => Value::Null,
                _ => anyhow::bail!("不支援的驗收資料型別。"),
            };
            let expected = if c["statistic"].is_null() {
                &c["expected"]
            } else {
                evidence::metric(&c["statistic"], evidence)?
            };
            let equal = match (value.as_f64(), expected.as_f64()) {
                (Some(a), Some(b)) => a == b,
                _ => &value == expected,
            };
            ensure!(
                equal
                    && !book
                        .worksheet_formula(sheet)?
                        .get_value(pos)
                        .is_some_and(|s| !s.is_empty()),
                "儲存格與指定值或型別不符。"
            );
            checks.push(json!({"sheet":sheet,"cell":c["cell"],"expected":expected}));
        }
    }
    Ok(json!(checks))
}
impl Engine {
    pub(super) async fn office_call(
        &self,
        row: &Input,
        role: Role,
        call: &str,
        name: &str,
        args: &Value,
        delegation: Option<(&str, &Value)>,
    ) -> Result<Value> {
        let mut tx = self.db.begin().await?;
        self.check_bound_job(&mut tx, row).await?;
        let instruction:String=sqlx::query_scalar("SELECT w.payload::jsonb->>'instruction' FROM jobs j JOIN web_jobs w ON w.engine_job=j.id AND w.owner=j.owner WHERE j.owner=$1 AND j.id=$2 AND NOT j.delivery_finalized AND w.status='running' AND NOT w.cancel_requested FOR UPDATE OF j").bind(&row.owner).bind(&row.job).fetch_one(&mut *tx).await?;
        let hash = format!("{:x}", Sha256::digest(args.to_string()));
        let old:Option<(String,String,Option<String>)>=sqlx::query_as("SELECT name,args_hash,result FROM tool_receipts WHERE owner=$1 AND job=$2 AND call_id=$3").bind(&row.owner).bind(&row.job).bind(call).fetch_optional(&mut *tx).await?;
        if let Some((tool, digest, value)) = old {
            ensure!(tool == name && digest == hash, "呼叫收據不符。");
            return Ok(serde_json::from_str(&value.context("成果狀態須核對。")?)?);
        }
        let old_plan: Option<Value> = sqlx::query_scalar(
            "SELECT payload::jsonb FROM delivery_plans WHERE owner=$1 AND job=$2",
        )
        .bind(&row.owner)
        .bind(&row.job)
        .fetch_optional(&mut *tx)
        .await?;
        let result = match name {
            "plan_delivery" => {
                ensure!(
                    role == Role::Coordinator && delegation.is_none(),
                    "交付規格由協調者登記。"
                );
                let mut spec = new_plan(args, &instruction)?;
                self.bind_workbooks(&mut tx, row, &instruction, &mut spec)
                    .await?;
                if let Some(old) = old_plan {
                    ensure!(old == spec, "既有交付規格不能變更。");
                } else {
                    let count: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM artifacts WHERE owner=$1 AND job=$2",
                    )
                    .bind(&row.owner)
                    .bind(&row.job)
                    .fetch_one(&mut *tx)
                    .await?;
                    ensure!(count == 0, "必須在產檔前登記交付計畫。");
                    sqlx::query("INSERT INTO delivery_plans(owner,job,payload) VALUES($1,$2,$3)")
                        .bind(&row.owner)
                        .bind(&row.job)
                        .bind(spec.to_string())
                        .execute(&mut *tx)
                        .await?;
                }
                spec
            }
            writer
                if super::cad_delivery::is_writer(writer)
                    || matches!(
                        writer,
                        "create_word"
                            | "create_spreadsheet"
                            | "create_spreadsheet_report"
                            | "create_text"
                            | "create_slides"
                            | "edit_spreadsheet"
                            | "edit_text_run"
                            | "edit_artifact_text_run"
                    ) =>
            {
                let n = args["name"].as_str().context("缺少新檔名稱。")?;
                ensure!(
                    output_name(n)
                        && producer(role, n)
                        && ((matches!(name, "edit_spreadsheet" | "create_spreadsheet_report")
                            && ext(n).eq_ignore_ascii_case("xlsx"))
                            || (matches!(name, "edit_text_run" | "edit_artifact_text_run")
                                && super::office_edits::format(n).is_ok())
                            || (company_agent::office_writer(n) == Some(name))
                            || (super::cad_delivery::is_writer(name)
                                && ext(n).eq_ignore_ascii_case("dxf"))),
                    "檔案類型與製作者不符。"
                );
                let plan = old_plan.context("請先登記交付計畫。")?;
                self.verify_workbooks(row, &plan).await?;
                let workbook_spec = list(&plan, "files")
                    .iter()
                    .find(|f| f["name"] == n)
                    .unwrap_or(&Value::Null);
                ensure!(
                    workbook_spec["base_source"].is_null() || name == "edit_spreadsheet",
                    "原簿保留工作不能改成重建。"
                );
                let tool_hint = if ext(n).eq_ignore_ascii_case("dxf") {
                    "edit_cad_text"
                } else {
                    "edit_text_run"
                };
                if (tool_hint == "edit_cad_text" || super::office_edits::format(n).is_ok())
                    && required_edit(&instruction, n, tool_hint)
                {
                    ensure!(
                        name == tool_hint,
                        "指定來源修訂的成果須保留原檔，不能重新建立。"
                    );
                }
                self.plan_evidence(&mut tx, row, &plan).await?;
                let files = list(&plan, "files");
                ensure!(
                    files.iter().any(|f| f["name"] == n),
                    "必須依先前指定名稱產檔。"
                );
                if let Some((assignment, options)) = delegation {
                    ensure!(
                        (row.state.roles.as_ref().is_some_and(|j| j.specialist)
                            && role == Role::Engineering
                            && super::cad_delivery::is_writer(name))
                            || list(options, "outputs").iter().any(|f| f == n),
                        "這份檔案不在本次子任務的 outputs 內。"
                    );
                    self.assignment_evidence(&mut tx, row, list(options, "requires_evidence"))
                        .await?;
                    self.claim_office(&mut tx, row, role, assignment, options, &plan)
                        .await?;
                } else {
                    ensure!(
                        role == Role::Coordinator
                            && !row.state.roles.as_ref().is_some_and(|j| j.specialist),
                        "缺少子任務授權。"
                    );
                    let occupied:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assignment_claims WHERE owner=$1 AND job=$2 AND (payload::jsonb->'outputs') ? $3)").bind(&row.owner).bind(&row.job).bind(n).fetch_one(&mut *tx).await?;
                    ensure!(!occupied, "已指派給其他製作者。");
                }
                if name == "edit_artifact_text_run" {
                    self.revise_office_draft(&mut tx, row, role, args).await?
                } else {
                    let bytes = if name == "create_spreadsheet_report" {
                        company_agent::bound_reads::pdf::calculate_report(args).await?
                    } else if name == "edit_spreadsheet" {
                        self.edit_bound_workbook(row, workbook_spec, args).await?
                    } else if name == "edit_text_run" {
                        self.edit_source_run(row, args).await?
                    } else if super::cad_delivery::is_writer(name) {
                        self.render_cad_draft(row, name, args).await?
                    } else {
                        let args = args.clone();
                        let tool = name.to_owned();

                        tokio::task::spawn_blocking(move || {
                            company_agent::render_office(&tool, &args)
                        })
                        .await??
                    };
                    let details = if name == "create_spreadsheet_report" {
                        Some(company_agent::office_reader::report_metadata(&bytes, args)?)
                    } else {
                        None
                    };
                    let mut result = write_native_draft(&mut tx, row, n, bytes).await?;
                    if let Some(details) = details {
                        result
                            .as_object_mut()
                            .unwrap()
                            .extend(details.as_object().unwrap().clone());
                    }
                    if name == "edit_spreadsheet" {
                        result["source"] = workbook_spec["base_source"].clone();
                    }
                    result
                }
            }
            "supersede_artifact" => {
                ensure!(
                    role == Role::Coordinator && delegation.is_none(),
                    "僅協調者可取代草稿。"
                );
                self.supersede_office_draft(&mut tx, row, &old_plan.context("缺少交付計畫")?, args)
                    .await?
            }
            "validate_delivery" => {
                let plan = old_plan.context("請先登記交付計畫。")?;
                self.verify_workbooks(row, &plan).await?;
                let evidence = self.plan_evidence(&mut tx, row, &plan).await?;
                let files = self.calendar_outputs(&mut tx, row).await?;
                for spec in list(&plan, "files") {
                    ensure!(
                        files.iter().any(|f| f["name"] == spec["name"]),
                        "缺少計畫要求的檔案。"
                    );
                }
                let mut receipts = vec![];
                for f in files.iter().filter(|f| f["office"] == true) {
                    let id = f["id"].as_str().context("缺少已登記草稿。")?;
                    let sha = f["sha256"].as_str().context("缺少檔案雜湊。")?;
                    let n = f["name"].as_str().unwrap();
                    let bytes: Vec<u8> = sqlx::query_scalar(
                        "SELECT data FROM artifacts WHERE owner=$1 AND job=$2 AND id=$3 AND sha=$4",
                    )
                    .bind(&row.owner)
                    .bind(&row.job)
                    .bind(id)
                    .bind(sha)
                    .fetch_one(&mut *tx)
                    .await?;
                    let spec = list(&plan, "files")
                        .iter()
                        .find(|f| f["name"] == n)
                        .unwrap_or(&Value::Null);
                    self.verify_workbook_receipt(&mut tx, row, f, spec).await?;
                    let checks = if ext(n).eq_ignore_ascii_case("dxf") {
                        let proof =
                            super::cad_delivery::inspect_dxf(&bytes, &json!({"limit":1})).await?;
                        json!([{"entity_count":proof["total_blocks"],"entity_types":proof["entity_types"]}])
                    } else {
                        validate(n, &bytes, spec, &evidence)?
                    };
                    let r = json!({"id":id,"name":n,"sha256":sha,"checks":checks,"valid":true,"status":"passed","evidence_ids":evidence.values().map(|e|&e["evidence_id"]).collect::<Vec<_>>()});
                    sqlx::query("INSERT INTO artifact_validations(owner,job,artifact,sha,payload) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING").bind(&row.owner).bind(&row.job).bind(id).bind(sha).bind(r.to_string()).execute(&mut *tx).await?;
                    receipts.push(r);
                }
                json!({"validations":receipts})
            }
            _ => anyhow::bail!("工具未啟用。"),
        };
        self.check_bound_job(&mut tx, row).await?;
        sqlx::query("INSERT INTO tool_receipts(owner,job,call_id,name,args_hash,result) VALUES($1,$2,$3,$4,$5,$6)").bind(&row.owner).bind(&row.job).bind(call).bind(name).bind(&hash).bind(result.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit(job,owner,action,status,created) VALUES($1,$2,$3,'done',extract(epoch FROM now()))").bind(&row.job).bind(&row.owner).bind(name).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(result)
    }
    pub(super) async fn delivery_ready(
        &self,
        db: &mut PgConnection,
        row: &Input,
        files: &[Value],
    ) -> Result<bool> {
        let plan:Option<(Value,bool)>=sqlx::query_as("SELECT p.payload::jsonb,EXISTS(SELECT FROM tool_receipts t WHERE t.owner=p.owner AND t.job=p.job AND t.name='plan_delivery' AND t.result::jsonb=p.payload::jsonb) FROM delivery_plans p WHERE p.owner=$1 AND p.job=$2").bind(&row.owner).bind(&row.job).fetch_optional(&mut *db).await?;
        let Some((spec, owned)) = plan else {
            let request = row
                .state
                .history
                .last()
                .and_then(|m| m["content"].as_str())
                .unwrap_or_default();
            return Ok(
                files.iter().all(|f| f["office"] != true) && enforce_explicit(request, &[]).is_ok()
            );
        };
        if self.verify_workbooks(row, &spec).await.is_err() {
            return Ok(false);
        }
        if !list(&spec, "statistics").is_empty()
            && self.plan_evidence(db, row, &spec).await.is_err()
        {
            return Ok(false);
        }
        Ok(owned
            && row.state.roles.as_ref().is_some_and(|j| j.office)
            && files
                .iter()
                .filter(|f| f["office"] == true)
                .all(|f| f["validated"] == true)
            && list(&spec, "files").iter().all(|s| {
                files
                    .iter()
                    .any(|f| f["office"] == true && f["name"] == s["name"])
            }))
    }
    pub(super) async fn claim_office(
        &self,
        db: &mut PgConnection,
        row: &Input,
        role: Role,
        assignment: &str,
        options: &Value,
        plan: &Value,
    ) -> Result<()> {
        let outputs = list(options, "outputs");
        use unicode_casefold::UnicodeCaseFold;
        let specialist = row.state.roles.as_ref().is_some_and(|j| j.specialist);
        let key = match options["work_key"].as_str() {
            Some(key) => key,
            None if specialist => anyhow::bail!("專責委派需要穩定 work_key。"),
            None => assignment,
        };
        ensure!(
            !specialist || outputs.is_empty() || matches!(role, Role::Data | Role::Document),
            "專責模式的 Office outputs 只開放給 data 或 document。"
        );
        let mut seen = HashSet::new();
        ensure!(
            outputs
                .iter()
                .all(|s| s.as_str().is_some_and(|n| producer(role, n)
                    && output_name(n)
                    && seen.insert(n.case_fold().collect::<String>())
                    && list(plan, "files").iter().any(|f| f["name"] == n))),
            "子任務檔名與已登記規格不符。"
        );
        let mut spec = json!({"role":role.name(),"task":options["task"],"context":options["context"],"outputs":outputs,"revises_assignments":list(options,"revises_assignments"),"requires_evidence":list(options,"requires_evidence"),"resolves_assignments":list(options,"resolves_assignments")});
        if specialist {
            spec["context"] = json!(options["context"].as_str().unwrap_or_default());
            // The same logical task under a new key must not buy another specialist run.
            for field in [
                "outputs",
                "revises_assignments",
                "requires_evidence",
                "resolves_assignments",
            ] {
                let values = spec[field]
                    .as_array_mut()
                    .context("invalid assignment claim")?;
                values.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            }
        }
        let existing:Vec<(String,String,Value)>=sqlx::query_as("SELECT work_key,call_id,payload::jsonb FROM assignment_claims WHERE owner=$1 AND job=$2 ORDER BY sequence").bind(&row.owner).bind(&row.job).fetch_all(&mut *db).await?;
        let mut latest = std::collections::HashMap::new();
        for (k, c, v) in existing {
            if k == key || c == assignment {
                ensure!(
                    c == assignment && k == key && v == spec,
                    "子任務識別已被使用。"
                );
                return Ok(());
            }
            ensure!(v != spec, "子任務已登記。");
            for output in list(&v, "outputs").iter().filter_map(Value::as_str) {
                latest.insert(
                    output.case_fold().collect::<String>(),
                    (c.clone(), v["role"].clone()),
                );
            }
        }
        for n in &seen {
            if let Some((id, agent)) = latest.get(n) {
                ensure!(
                    agent == role.name()
                        && ["resolves_assignments", "revises_assignments"]
                            .iter()
                            .any(|k| list(options, k).iter().any(|o| o == id)),
                    "此成果已有其他製作者。"
                );
            }
        }
        sqlx::query("INSERT INTO assignment_claims(owner,job,work_key,call_id,payload) VALUES($1,$2,$3,$4,$5)").bind(&row.owner).bind(&row.job).bind(key).bind(assignment).bind(spec.to_string()).execute(&mut *db).await?;
        Ok(())
    }
}

pub(super) async fn write_native_draft(
    db: &mut PgConnection,
    row: &Input,
    n: &str,
    bytes: Vec<u8>,
) -> Result<Value> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= 20_000_000,
        "產出大小不符。"
    );
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM artifacts WHERE owner=$1 AND job=$2 AND lower(name)=lower($3) AND lifecycle<>'superseded')",
    )
    .bind(&row.owner)
    .bind(&row.job)
    .bind(n)
    .fetch_one(&mut *db)
    .await?;
    ensure!(!exists, "同名草稿已存在。");
    let id = Uuid::new_v4().to_string();
    let sha = format!("{:x}", Sha256::digest(&bytes));
    sqlx::query("INSERT INTO artifacts(id,job,owner,name,sha,data) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(&id)
        .bind(&row.job)
        .bind(&row.owner)
        .bind(n)
        .bind(&sha)
        .bind(bytes)
        .execute(&mut *db)
        .await?;
    Ok(json!({"id":id,"name":n,"sha256":sha,"lifecycle":"draft"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_file_plans_bind_names_and_prevent_source_substitution() {
        let instruction =
            "請讀取 input.xlsx。製作「現場摘要.docx」，並建立 data.xlsx，讀回 source.txt。";
        assert_eq!(
            required_outputs(instruction),
            ["現場摘要.docx", "data.xlsx"]
        );
        let spec = json!({"files":[{"name":"現場摘要.docx","texts":[{"text":"檢查完成"}]},{"name":"data.xlsx","sheet_names":["現場"]}]});
        assert!(new_plan(&spec, instruction).is_ok());
        assert!(new_plan(&spec, "建立 x.xlsx").is_err());
        assert!(new_plan(&spec, "使用 edit_spreadsheet 另存 data.xlsx").is_ok());
        assert!(new_plan(&spec, "建立 data.xlsx 「現場」工作表 B2=合計值").is_err());
        assert_eq!(
            required_outputs("Create result.docx using source.txt."),
            ["result.docx"]
        );
        assert!(new_plan(&json!({"files":[{"name":"../leak.docx"}]}), "").is_err());
        assert!(new_plan(&json!({"files":[{"name":"x.docx"},{"name":"X.docx"}]}), "").is_err());
    }

    #[test]
    fn validation_reopens_generated_files_and_checks_exact_types_and_sheet_order() {
        let bytes=company_agent::render_office("create_spreadsheet",&json!({"name":"report.xlsx","sheets":[{"name":"QA","rows":[["Name",true],["Metric",17]]}]})).unwrap();
        let rule = json!({"sheet_names":["QA"],"cells":[{"sheet":"QA","cell":"B2","expected":17}]});
        assert!(validate("report.xlsx", &bytes, &rule, &Default::default()).is_ok());
        let mut wrong = rule.clone();
        wrong["cells"][0]["expected"] = json!("17");
        assert!(validate("report.xlsx", &bytes, &wrong, &Default::default()).is_err());
        let mut wrong = rule;
        wrong["sheet_names"] = json!(["Other"]);
        assert!(validate("report.xlsx", &bytes, &wrong, &Default::default()).is_err());
        for (name, tool, args) in [
            (
                "brief.docx",
                "create_word",
                json!({"name":"brief.docx","title":"Brief","paragraphs":[{"text":"Fixture 14"}]}),
            ),
            (
                "brief.pptx",
                "create_slides",
                json!({"name":"brief.pptx","slides":[{"title":"Brief","bullets":["Fixture 14"]}]}),
            ),
            (
                "brief.md",
                "create_text",
                json!({"name":"brief.md","content":"Fixture 14"}),
            ),
        ] {
            let data = company_agent::render_office(tool, &args).unwrap();
            assert!(
                validate(
                    name,
                    &data,
                    &json!({"texts":[{"text":"Fixture 14"}]}),
                    &Default::default()
                )
                .is_ok(),
                "{name}"
            );
            assert!(validate(
                name,
                &data,
                &json!({"texts":[{"text":"wrong"}]}),
                &Default::default()
            )
            .is_err());
        }
    }
}
