//! Calculate a newly authored workbook in the private, networkless Office subprocess.
use super::*;
use rust_xlsxwriter::{Chart, ChartType, Workbook};
use std::process::{Command, Stdio};
fn items<'a>(args: &'a Value, key: &str) -> &'a [Value] {
    args[key].as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn dimensions(sheet: &Value) -> Result<(u32, u32)> {
    let rows = sheet["rows"].as_array().context("invalid report rows")?;
    let cols = rows
        .iter()
        .filter_map(Value::as_array)
        .map(Vec::len)
        .max()
        .unwrap_or_default();
    ensure!(
        rows.len() <= 1000 && cols <= 100,
        "oversized report worksheet"
    );
    Ok((rows.len() as u32, cols as u32))
}
fn author(args: &Value, target: &Path) -> Result<()> {
    static VALID: std::sync::LazyLock<jsonschema::Validator> = std::sync::LazyLock::new(|| {
        let catalogue: Value =
            serde_json::from_str(include_str!("../bin/dispatcher/roles/specialists.json")).unwrap();
        let entry = catalogue["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["function"]["name"] == "create_spreadsheet_report")
            .unwrap();
        jsonschema::validator_for(&entry["function"]["parameters"]).unwrap()
    });
    ensure!(VALID.is_valid(args), "invalid spreadsheet report");
    let mut book = Workbook::new();
    crate::office::populate_workbook(&mut book, args)?;
    let mut specs = HashMap::new();
    for s in items(args, "sheets") {
        specs.insert(s["name"].as_str().unwrap(), s);
    }
    let mut formulas = HashMap::<&str, HashMap<formula::Cell, String>>::new();
    for f in items(args, "formulas") {
        let name = f["sheet"].as_str().unwrap();
        let spec = specs.get(name).context("unknown formula sheet")?;
        let (rows, cols) = dimensions(spec)?;
        let key = position(f["cell"].as_str().unwrap())?;
        let expr = f["formula"].as_str().unwrap();
        ensure!(
            key.0 <= rows
                && key.1 <= cols
                && spec["rows"][(key.0 - 1) as usize][(key.1 - 1) as usize].is_null(),
            "formula needs an empty target inside original rows"
        );
        formula::parse(expr, rows, cols)?;
        ensure!(
            formulas
                .entry(name)
                .or_default()
                .insert(key, expr.to_owned())
                .is_none(),
            "duplicate formula"
        );
        book.worksheet_from_name(name)?
            .set_formula_result_default("")
            .write_formula(key.0 - 1, (key.1 - 1) as u16, expr)?;
    }
    for (name, items) in formulas {
        formula::check_dependencies(
            &items,
            &items.keys().copied().collect::<Vec<_>>(),
            dimensions(specs[name])?,
        )?;
    }
    for item in items(args, "charts") {
        let name = item["sheet"].as_str().unwrap();
        let (rows, cols) = dimensions(specs.get(name).context("unknown chart sheet")?)?;
        let first = item["start_row"].as_u64().unwrap() as u32;
        let last = item["end_row"].as_u64().unwrap() as u32;
        let category = item["category_column"].as_u64().unwrap() as u32;
        let value = item["value_column"].as_u64().unwrap() as u32;
        ensure!(
            first <= last && last <= rows && category.max(value) <= cols,
            "chart range outside supplied data"
        );
        let mut chart = Chart::new(if item["kind"] == "line" {
            ChartType::Line
        } else {
            ChartType::Column
        });
        chart.title().set_name(item["title"].as_str().unwrap());
        chart
            .add_series()
            .set_categories((
                name,
                first - 1,
                (category - 1) as u16,
                last - 1,
                (category - 1) as u16,
            ))
            .set_values((
                name,
                first - 1,
                (value - 1) as u16,
                last - 1,
                (value - 1) as u16,
            ));
        let (r, c) = position(item["anchor"].as_str().unwrap_or("E2"))?;
        book.worksheet_from_name(name)?
            .insert_chart(r - 1, (c - 1) as u16, &chart)?;
    }
    book.save(target)?;
    Ok(())
}
pub fn metadata(bytes: &[u8], args: &Value) -> Result<Value> {
    let mut book = Xlsx::new(Cursor::new(bytes))?;
    let mut outputs = vec![];
    for spec in items(args, "sheets") {
        let sheet = spec["name"].as_str().context("missing report sheet")?;
        let data = book.worksheet_range(sheet)?;
        ensure!(
            !data
                .used_cells()
                .any(|(_, _, c)| matches!(c, Data::Error(_))),
            "calculation produced a cell error"
        );
        for (idx, row) in items(spec, "rows").iter().enumerate() {
            for (col, v) in row.as_array().context("invalid rows")?.iter().enumerate() {
                if !v.is_null() {
                    ensure!(
                        workbook_edit::same(&cell(data.get_value((idx as u32, col as u32))).1, v),
                        "calculation changed a literal input"
                    );
                }
            }
        }
    }
    for f in items(args, "formulas") {
        let sheet = f["sheet"].as_str().context("missing formula worksheet")?;
        let (r, c) = position(f["cell"].as_str().context("missing target cell")?)?;
        let pos = (r - 1, c - 1);
        ensure!(
            book.worksheet_formula(sheet)?
                .get_value(pos)
                .is_some_and(|q| !q.is_empty()),
            "converted formula missing"
        );
        let numbers = book.worksheet_range(sheet)?;
        let val = cell(numbers.get_value(pos)).1;
        ensure!(
            val.as_f64().is_some_and(f64::is_finite),
            "formula requires a finite numeric result"
        );
        outputs.push(json!({"sheet":sheet,"cell":f["cell"],"formula":f["formula"],"value":val}));
    }
    let z = zip::ZipArchive::new(Cursor::new(bytes))?;
    let charts = z
        .file_names()
        .filter_map(|n| n.ok())
        .filter(|n| part_number(n, "xl/charts/chart").is_some())
        .count();
    ensure!(
        charts == items(args, "charts").len(),
        "unexpected chart count"
    );
    Ok(
        json!({"engine":"LibreOffice Calc","formula_results":outputs,"chart_count":charts,"notice":"僅重算新建報表內指定的同表公式。圖表外觀須另外校對。"}),
    )
}
pub(super) fn calculate(args: &Value) -> Result<Vec<u8>> {
    let tmp = tempfile::tempdir()?;
    let profile = tmp.path().join("profile");
    std::fs::create_dir_all(profile.join("user"))?;
    std::fs::write(
        profile.join("user/registrymodifications.xcu"),
        r#"<oor:items xmlns:oor="http://openoffice.org/2001/registry"><item oor:path="/org.openoffice.Office.Common/Security/Scripting"><prop oor:name="MacroSecurityLevel" oor:op="fuse"><value>3</value></prop></item></oor:items>"#,
    )?;
    let source = tmp.path().join("report.xlsx");
    author(args, &source)?;
    let out = tmp.path().join("out");
    std::fs::create_dir(&out)?;
    let status = Command::new("/usr/bin/libreoffice")
        // Calc allocates large per-thread stacks while loading its formula engine.
        // Keep the isolated process within its address-space limit on large hosts.
        .env("MAX_CONCURRENCY", "2")
        .env("OMP_NUM_THREADS", "2")
        .env("SAL_USE_VCLPLUGIN", "svp")
        .env(
            "URE_BOOTSTRAP",
            "vnd.sun.star.pathname:/usr/lib/libreoffice/program/fundamentalrc",
        )
        .env_remove("LD_LIBRARY_PATH")
        .arg(format!(
            "-env:UserInstallation=file://{}",
            profile.display()
        ))
        .args([
            "--headless",
            "--nologo",
            "--nodefault",
            "--nofirststartwizard",
            "--norestore",
            "--convert-to",
            "xlsx:Calc MS Excel 2007 XML",
            "--outdir",
        ])
        .arg(&out)
        .arg(source)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    ensure!(status.success(), "calculation engine failed");
    let target = out.join("report.xlsx");
    ensure!(
        target.metadata()?.len() <= 20_000_000,
        "report exceeds limit"
    );
    let bytes = std::fs::read(target)?;
    validate(Cursor::new(&bytes), "xlsx")?;
    metadata(&bytes, args)?;
    Ok(bytes)
}
