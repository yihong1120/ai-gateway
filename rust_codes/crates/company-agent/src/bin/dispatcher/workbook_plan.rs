//! Bind native edits to the exact workbook already read by this job.
use super::{list, Engine, Input};
use anyhow::{ensure, Context, Result};
use company_agent::bound_reads::pdf;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::{collections::HashSet, io::Write};

fn preservation_targets(instruction: &str, files: &[Value]) -> HashSet<String> {
    let workbooks: Vec<_> = files
        .iter()
        .filter_map(|v| v["name"].as_str())
        .filter(|n| n.to_lowercase().ends_with(".xlsx"))
        .collect();
    let explicit = instruction.contains("edit_spreadsheet");
    let denotes_preservation = [
        "保留原簿",
        "修改原簿",
        "沿用原簿",
        "保留原工作簿",
        "修改原工作簿",
        "沿用原工作簿",
        "保留原活頁簿",
        "保留原始活頁簿",
        "preserve the original workbook",
        "edit the existing workbook",
    ]
    .iter()
    .any(|s| instruction.to_lowercase().contains(s));
    if workbooks.len() == 1 && (denotes_preservation || explicit) {
        return [workbooks[0].to_string()].into();
    }
    let mut matched = HashSet::new();
    for clause in instruction.split(['。', '\n']) {
        for tail in clause.split("edit_spreadsheet").skip(1) {
            let first = tail.split("create_spreadsheet").next().unwrap_or(tail);
            if let Some(name) = super::required_outputs(first)
                .into_iter()
                .next()
                .filter(|n| workbooks.contains(&n.as_str()))
            {
                matched.insert(name);
            }
        }
    }
    matched
}
fn same(a: &Value, b: &Value) -> bool {
    a == b
        || a.as_f64()
            .zip(b.as_f64())
            .is_some_and(|(x, y)| x == y && x.abs() < 9_007_199_254_740_992.0)
}
fn bind_literals(spec: &mut Value, instruction: &str, sheets: &[Value]) -> Result<()> {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"「([^」\n]{1,31})」\s*([A-Z]{1,2}[1-9][0-9]{0,3})\s*(?:(?:由|從)\s*[+-]?[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?\s*)?改(?:成|為)?\s*(「[^」\n]*」|『[^』\n]*』|"[^"\n]*"|[+-]?[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)"#).unwrap()
    });
    let rules = spec["cells"].as_array_mut().context("缺少驗收欄位。")?;
    for m in RE.captures_iter(instruction) {
        let before = instruction[..m.get(0).unwrap().start()].trim_end();
        if ["不要", "不必", "禁止", "勿", "無需"].iter().any(|n| {
            before.ends_with(n)
                || before
                    .strip_suffix(['把', '將'])
                    .is_some_and(|b| b.trim_end().ends_with(n))
        }) {
            continue;
        }
        ensure!(sheets.iter().any(|s| s == &m[1]), "原簿沒有指定的工作表。");
        let token = &m[3];
        ensure!(token.chars().count() <= 5002, "修改文字超出上限。");
        let value = if let Some(v) = [('「', '」'), ('『', '』'), ('"', '"')]
            .iter()
            .find_map(|(a, b)| token.strip_prefix(*a)?.strip_suffix(*b))
        {
            json!(v)
        } else {
            let rest = &instruction[m.get(3).unwrap().end()..];
            if rest.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_')) {
                continue;
            }
            let num = token.trim_start_matches('+');
            if let Ok(n) = num.parse::<i64>() {
                json!(n)
            } else {
                let n = num.parse::<f64>()?;
                ensure!(n.is_finite(), "無效的數值。");
                json!(n)
            }
        };
        if let Some(rule) = rules
            .iter()
            .find(|r| r["sheet"] == m[1] && r["cell"] == m[2])
        {
            ensure!(
                rule["statistic"].is_null()
                    && rule["formula"] != true
                    && same(&rule["expected"], &value),
                "明確修改與交付規格衝突。"
            );
        } else {
            ensure!(rules.len() < 100, "修改範圍超出上限。");
            rules.push(json!({"sheet":&m[1],"cell":&m[2],"expected":value}));
        }
    }
    Ok(())
}
impl Engine {
    async fn workbook_source(&self, row: &Input, source: &Value) -> Result<Vec<u8>> {
        let root = source["root"].as_str().context("缺少原簿範圍。")?;
        let path = source["path"]
            .as_str()
            .filter(|p| p.to_ascii_lowercase().ends_with(".xlsx"))
            .context("缺少原簿路徑。")?;
        let data = self.source_bytes(row, root, path).await?;
        ensure!(
            source["sha256"] == format!("{:x}", Sha256::digest(&data)),
            "原簿來源已變更。"
        );
        Ok(data)
    }
    pub(super) async fn bind_workbooks(
        &self,
        db: &mut PgConnection,
        row: &Input,
        instruction: &str,
        spec: &mut Value,
    ) -> Result<()> {
        let targets = preservation_targets(instruction, list(spec, "files"));
        let files = spec["files"].as_array_mut().context("缺少計畫檔名。")?;
        if targets.is_empty() {
            ensure!(
                files.iter().all(|f| f["base_source"].is_null()),
                "未要求保留原簿。"
            );
            return Ok(());
        }
        let reads:Vec<Value>=sqlx::query_scalar("SELECT DISTINCT jsonb_build_object('root',result::jsonb->>'root','path',result::jsonb->>'path','sha256',result::jsonb->>'sha256') FROM tool_receipts WHERE owner=$1 AND job=$2 AND name IN ('read_spreadsheet','analyze_spreadsheet','read_file') AND result::jsonb->>'path' ~* '[.]xlsx$' AND result::jsonb->>'sha256' ~ '^[a-f0-9]{64}$'").bind(&row.owner).bind(&row.job).fetch_all(&mut *db).await?;
        for f in files {
            let name = f["name"].as_str().context("缺少檔名。")?;
            if !targets.contains(name) {
                ensure!(f["base_source"].is_null(), "此檔案沒有保留原簿的要求。");
                continue;
            }
            let source = if f["base_source"].is_null() {
                ensure!(reads.len() == 1, "請先實際讀取原簿，多個來源時需指定版本。");
                reads[0].clone()
            } else {
                f["base_source"].clone()
            };
            ensure!(reads.contains(&source), "缺少本工作讀取原簿的憑據。");
            let bytes = self.workbook_source(row, &source).await?;
            let mut source_file = tempfile::NamedTempFile::new()?;
            source_file.write_all(&bytes)?;
            let result = pdf::sheet(source_file.path(), &json!({"row_limit":1,"column_limit":1}))
                .await
                .map_err(|_| anyhow::anyhow!("無法核對原簿工作表。"))?;
            let sheets = list(&result, "sheets")
                .iter()
                .map(|s| s["name"].clone())
                .collect::<Vec<_>>();
            ensure!(
                !sheets.is_empty()
                    && (list(f, "sheet_names").is_empty()
                        || list(f, "sheet_names") == sheets.as_slice())
                    && list(f, "cells")
                        .iter()
                        .all(|r| sheets.contains(&r["sheet"])),
                "原簿沒有指定工作表，或順序不符。"
            );
            if targets.len() == 1 {
                bind_literals(f, instruction, &sheets)?;
            }
            f["base_source"] = source;
            f["sheet_names"] = json!(sheets);
        }
        Ok(())
    }
    pub(super) async fn verify_workbooks(&self, row: &Input, plan: &Value) -> Result<()> {
        let mut seen = HashSet::new();
        for f in list(plan, "files") {
            let s = &f["base_source"];
            if !s.is_null() && seen.insert(s.to_string()) {
                self.workbook_source(row, s).await?;
            }
        }
        Ok(())
    }
    pub(super) async fn edit_bound_workbook(
        &self,
        row: &Input,
        spec: &Value,
        args: &Value,
    ) -> Result<Vec<u8>> {
        let source = &spec["base_source"];
        ensure!(
            !source.is_null()
                && ["root", "path", "sha256"]
                    .iter()
                    .all(|k| source[*k] == args[*k]),
            "編輯須使用已繫結的原簿。"
        );
        for change in list(args, "changes") {
            if let Some(rule) = list(spec, "cells").iter().find(|r| {
                r["sheet"] == change["sheet"]
                    && r["cell"] == change["cell"]
                    && r["statistic"].is_null()
            }) {
                ensure!(
                    same(&change["value"], &rule["expected"])
                        && (change["formula"] == true) == (rule["formula"] == true),
                    "修改型別或公式與已確定需求不符。"
                );
            }
        }
        let bytes = self.workbook_source(row, source).await?;
        Ok(pdf::edit_office_run(&bytes, "xlsx", args).await?)
    }
    pub(super) async fn verify_workbook_receipt(
        &self,
        db: &mut PgConnection,
        row: &Input,
        file: &Value,
        expected: &Value,
    ) -> Result<()> {
        if !expected["base_source"].is_null() {
            let receipt:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM tool_receipts WHERE owner=$1 AND job=$2 AND name='edit_spreadsheet' AND result::jsonb->>'id'=$3 AND result::jsonb->>'sha256'=$4 AND result::jsonb->'source'=$5)").bind(&row.owner).bind(&row.job).bind(file["id"].as_str()).bind(file["sha256"].as_str()).bind(&expected["base_source"]).fetch_one(&mut *db).await?;
            ensure!(receipt, "缺少已繫結原簿的修改憑據。");
        }
        Ok(())
    }
}
#[test]
fn explicit_cell_changes_preserve_scalar_types_and_reject_conflicting_requests() {
    let mut spec = json!({"cells":[]});
    let sheets = [json!("Survey")];
    bind_literals(
        &mut spec,
        "請保留原簿，將「Survey」B2由12改為17，並將「Survey」C2改為「17」。",
        &sheets,
    )
    .unwrap();
    assert_eq!(spec["cells"][0]["expected"], 17);
    assert_eq!(spec["cells"][1]["expected"], "17");
    assert!(bind_literals(&mut spec, "將「Survey」B2改為18。", &sheets).is_err());
    assert!(bind_literals(&mut spec, "將「Other」B2改為18。", &sheets).is_err());
}
