//! Update only authorised cells and invalidate obsolete cached Excel calculations.
use super::*;
use std::{io::Write, ops::Range};
type Node<'a> = roxmltree::Node<'a, 'a>;
type Patch = (Range<usize>, String);
const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
fn tag<'a>(n: Node<'a>, name: &str) -> bool {
    n.has_tag_name((X, name))
}
fn attr<'a>(n: Node<'a>, name: &str) -> Result<&'a str> {
    n.attribute(name).context("missing workbook attribute")
}
fn apply(raw: &str, mut patches: Vec<Patch>) -> Result<String> {
    patches.sort_by_key(|p| (p.0.start, p.0.end));
    let mut output = String::new();
    let mut offset = 0;
    for (r, text) in patches {
        ensure!(
            r.start >= offset && r.end >= r.start,
            "overlapping worksheet change"
        );
        output.push_str(&raw[offset..r.start]);
        output.push_str(&text);
        offset = r.end;
    }
    output.push_str(&raw[offset..]);
    xml(&output)?;
    Ok(output)
}
fn before_close(raw: &str, n: Node<'_>, new: &str) -> Result<Patch> {
    let r = n.range();
    let segment = &raw[r.clone()];
    if segment.ends_with("/>") {
        let colon = segment[1..]
            .find(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .context("bad opening element")?;
        let name = &segment[1..colon + 1];
        return Ok((r.end - 2..r.end, format!(">{new}</{name}>")));
    }
    let at = r.start + segment.rfind("</").context("missing end element")?;
    Ok((at..at, new.to_owned()))
}
fn xml_text(s: &str) -> Result<String> {
    ensure!(
        s.chars().count() <= 16000
            && !s
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')),
        "invalid cell text"
    );
    Ok(s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;"))
}
fn change_value(cell: Option<Node<'_>>, sheet: Node<'_>, change: &Value) -> Result<String> {
    let position = change["cell"]
        .as_str()
        .context("invalid change coordinate")?;
    if let Some(c) = cell {
        ensure!(
            c.attributes()
                .all(|a| a.namespace().is_none() && matches!(a.name(), "r" | "s" | "t"))
                && c.children()
                    .filter(|n| n.is_element())
                    .all(|n| tag(n, "f") || tag(n, "v") || tag(n, "is")),
            "cell has unsupported extensions"
        );
    }
    let style = if let Some(other) = change["style_from"].as_str() {
        sheet
            .descendants()
            .find(|n| tag(*n, "c") && n.attribute("r") == Some(other))
            .context("unknown style source")?
            .attribute("s")
    } else {
        cell.and_then(|c| c.attribute("s"))
    };
    let style = if let Some(style) = style {
        format!(" s=\"{}\"", style.parse::<u32>()?)
    } else {
        String::new()
    };
    let value = &change["value"];
    let (ty, body) = if change["formula"] == true {
        let s = value
            .as_str()
            .and_then(|v| v.strip_prefix('='))
            .context("invalid formula")?;
        ("", format!("<f>{}</f>", xml_text(s)?))
    } else {
        match value {
            Value::Null => ("", String::new()),
            Value::String(s) => (
                " t=\"inlineStr\"",
                format!("<is><t xml:space=\"preserve\">{}</t></is>", xml_text(s)?),
            ),
            Value::Bool(v) => (" t=\"b\"", format!("<v>{}</v>", u8::from(*v))),
            Value::Number(n) => ("", format!("<v>{n}</v>")),
            _ => anyhow::bail!("unsupported cell value"),
        }
    };
    Ok(format!(
        r#"<c xmlns="{X}" r="{position}"{style}{ty}>{body}</c>"#
    ))
}
pub(super) fn same(actual: &Value, expected: &Value) -> bool {
    match (actual.as_number(), expected.as_number()) {
        (Some(a), Some(b)) => {
            a == b
                || (a.as_f64() == b.as_f64()
                    && a.as_f64()
                        .is_some_and(|n| n.abs() < 9_007_199_254_740_992.0))
        }
        _ => actual == expected,
    }
}
fn sheet_patches(
    raw: &str,
    book: &mut Xlsx<File>,
    name: &str,
    changes: &[&Value],
) -> Result<Vec<Patch>> {
    let tree = xml(raw)?;
    let sheet = tree.root_element();
    ensure!(
        tag(sheet, "worksheet")
            && !sheet
                .children()
                .any(|n| tag(n, "sheetProtection") || tag(n, "extLst")),
        "protected or extended worksheet"
    );
    let body = sheet
        .children()
        .find(|n| tag(*n, "sheetData"))
        .context("no sheet data")?;
    let mut rows = BTreeMap::new();
    let mut cells = BTreeMap::new();
    let mut formulas = HashMap::new();
    let mut dims = (0, 0);
    let mut patches = vec![];
    for row in body.children().filter(|n| tag(*n, "row")) {
        let r: u32 = attr(row, "r")?.parse()?;
        ensure!(rows.insert(r, row).is_none(), "duplicate row");
        for n in row.children().filter(|n| tag(*n, "c")) {
            let key = position(attr(n, "r")?)?;
            ensure!(
                key.0 == r && cells.insert(key, n).is_none(),
                "duplicate or misplaced cell"
            );
            dims = (dims.0.max(r), dims.1.max(key.1));
            if let Some(f) = n.children().find(|n| tag(*n, "f")) {
                ensure!(f.attributes().len() == 0, "shared, array or table formula");
                formulas.insert(key, format!("={}", f.text().unwrap_or_default()));
            }
        }
    }
    let mut changed = HashSet::new();
    let mut inserted = BTreeMap::<u32, Vec<(u32, String)>>::new();
    let mut new_formulas = vec![];
    let data = book.worksheet_range(name)?;
    let mut merged = vec![];
    for m in sheet.descendants().filter(|n| tag(*n, "mergeCell")) {
        let range = attr(m, "ref")?;
        let (a, b) = range.split_once(':').unwrap_or((range, range));
        merged.push((position(a)?, position(b)?));
    }
    for op in changes {
        let k = position(op["cell"].as_str().context("missing cell")?)?;
        ensure!(
            k.0 <= dims.0 && k.1 <= dims.1 && rows.contains_key(&k.0) && changed.insert(k),
            "cell outside existing area, row missing or duplicate change"
        );
        ensure!(
            !merged.iter().any(|(a, b)| k != *a
                && a.0 <= k.0
                && k.0 <= b.0
                && a.1 <= k.1
                && k.1 <= b.1),
            "merged cell must be edited through its anchor"
        );
        let old = formulas
            .get(&k)
            .map(|f| json!(f))
            .unwrap_or_else(|| cell(data.get_value((k.0 - 1, k.1 - 1))).1);
        ensure!(
            same(&old, &op["expected"]),
            "source cell value or type changed"
        );
        if op["formula"] == true {
            formulas.insert(
                k,
                op["value"]
                    .as_str()
                    .context("new formula required")?
                    .to_owned(),
            );
            new_formulas.push(k);
        } else {
            formulas.remove(&k);
        }
        let current = cells.get(&k).copied();
        let fragment = change_value(current, sheet, op)?;
        if let Some(c) = current {
            patches.push((c.range(), fragment));
        } else {
            inserted.entry(k.0).or_default().push((k.1, fragment));
        }
    }
    formula::check_dependencies(&formulas, &new_formulas, dims)?;
    for (k, n) in &cells {
        if changed.contains(k) || !formulas.contains_key(k) {
            continue;
        }
        if let Some(t) = n.attribute_node("t") {
            patches.push((t.range(), String::new()));
        }
        for cache in n.children().filter(|v| tag(*v, "v")) {
            patches.push((cache.range(), String::new()));
        }
    }
    for (r, mut items) in inserted {
        items.sort_by_key(|(c, _)| *c);
        let mut tail = String::new();
        for (c, fragment) in items {
            if let Some((_, n)) = cells.range((r, c + 1)..=(r, u32::MAX)).next() {
                let start = n.range().start;
                patches.push((start..start, fragment));
            } else {
                tail.push_str(&fragment);
            }
        }
        if !tail.is_empty() {
            patches.push(before_close(raw, rows[&r], &tail)?);
        }
    }
    Ok(patches)
}

fn recalc(raw: &str) -> Result<String> {
    let w = xml(raw)?;
    let root = w.root_element();
    let node = root.children().find(|n| tag(*n, "calcPr"));
    let Some(n) = node else {
        return apply(
            raw,
            vec![before_close(
                raw,
                root,
                &format!(
                    r#"<calcPr xmlns="{X}" fullCalcOnLoad="1" forceFullCalc="1" calcMode="auto"/>"#
                ),
            )?],
        );
    };
    let mut patches = vec![];
    let mut extra = String::new();
    for (key, value) in [
        ("fullCalcOnLoad", "1"),
        ("forceFullCalc", "1"),
        ("calcMode", "auto"),
    ] {
        if let Some(a) = n.attribute_node(key) {
            patches.push((a.range_value(), value.to_owned()));
        } else {
            extra.push_str(&format!(" {key}=\"{value}\""));
        }
    }
    if !extra.is_empty() {
        let r = n.range();
        let head = &raw[r.clone()];
        let end = head[1..]
            .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .context("invalid calcPr")?
            + r.start
            + 1;
        patches.push((end..end, extra));
    }
    apply(raw, patches)
}
fn member(z: &mut zip::ZipArchive<File>, name: &str) -> Result<String> {
    let mut raw = String::new();
    z.by_name(name)?.read_to_string(&mut raw)?;
    Ok(raw)
}
pub(super) fn run(file: &Path, changes: &[Value]) -> Result<Vec<u8>> {
    ensure!(
        (1..=100).contains(&changes.len()),
        "too many workbook edits"
    );
    validate(File::open(file)?, "xlsx")?;
    let mut z = zip::ZipArchive::new(File::open(file)?)?;
    let mut book = Xlsx::new(File::open(file)?)?;
    let workbook = member(&mut z, "xl/workbook.xml")?;
    let rels = member(&mut z, "xl/_rels/workbook.xml.rels")?;
    let w = xml(&workbook)?;
    let relationships = xml(&rels)?;
    let mut paths = HashMap::new();
    let mut modifications = BTreeMap::new();
    ensure!(
        !w.descendants().any(|n| tag(n, "workbookProtection")
            && n.attributes()
                .any(|a| !matches!(a.value(), "0" | "false" | ""))),
        "protected workbook"
    );
    for sheet in w.descendants().filter(|n| tag(*n, "sheet")) {
        let id = sheet.attribute((R, "id")).context("unbound sheet")?;
        let name = attr(sheet, "name")?;
        let target = relationships
            .descendants()
            .find(|n| n.attribute("Id") == Some(id))
            .context("worksheet relation missing")?;
        ensure!(
            attr(target, "Type")?.ends_with("/worksheet"),
            "unsupported workbook sheet type"
        );
        let local = attr(target, "Target")?.trim_start_matches("/xl/");
        let path = format!("xl/{local}");
        ensure!(
            paths.insert(name, path.clone()).is_none(),
            "duplicate sheet name"
        );
        let changed: Vec<_> = changes.iter().filter(|c| c["sheet"] == name).collect();
        let raw = member(&mut z, &path)?;
        let patches = sheet_patches(&raw, &mut book, name, &changed)?;
        if !patches.is_empty() {
            modifications.insert(path, apply(&raw, patches)?);
        }
    }
    ensure!(
        changes
            .iter()
            .all(|c| c["sheet"].as_str().is_some_and(|s| paths.contains_key(s))),
        "unknown sheet"
    );
    modifications.insert("xl/workbook.xml".into(), recalc(&workbook)?);
    let names = z
        .file_names()
        .map(|n| n.map(|s| s.into_owned()))
        .collect::<zip::result::ZipResult<Vec<_>>>()?;
    let remove = names.iter().any(|n| n == "xl/calcChain.xml");
    for n in &names {
        if n.starts_with("xl/charts/") && n.ends_with(".xml") {
            let raw = member(&mut z, n)?;
            let d = xml(&raw)?;
            let patches = d
                .descendants()
                .filter(|v| {
                    v.is_element() && matches!(v.tag_name().name(), "numCache" | "strCache")
                })
                .map(|v| (v.range(), String::new()))
                .collect::<Vec<_>>();
            if !patches.is_empty() {
                modifications.insert(n.clone(), apply(&raw, patches)?);
            }
        }
        if remove
            && matches!(
                n.as_str(),
                "[Content_Types].xml" | "xl/_rels/workbook.xml.rels"
            )
        {
            let raw = member(&mut z, n)?;
            let d = xml(&raw)?;
            let patches = d
                .descendants()
                .filter(|v| {
                    v.attribute("Type")
                        .is_some_and(|t| t.ends_with("/calcChain"))
                        || v.attribute("PartName") == Some("/xl/calcChain.xml")
                })
                .map(|v| (v.range(), String::new()))
                .collect();
            modifications.insert(n.clone(), apply(&raw, patches)?);
        }
    }
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for i in 0..z.len() {
        let e = z.by_index(i)?;
        let n = e.name()?.to_string();
        if n == "xl/calcChain.xml" {
            continue;
        }
        if let Some(raw) = modifications.remove(&n) {
            let mut opt =
                zip::write::SimpleFileOptions::default().compression_method(e.compression());
            if let Some(v) = e.unix_mode() {
                opt = opt.unix_permissions(v);
            }
            if let Some(v) = e.last_modified() {
                opt = opt.last_modified_time(v);
            }
            out.start_file(n, opt)?;
            out.write_all(raw.as_bytes())?;
        } else {
            out.raw_copy_file(e)?;
        }
    }
    let bytes = out.finish()?.into_inner();
    ensure!(bytes.len() <= 20_000_000, "updated workbook exceeds limit");
    validate(Cursor::new(&bytes), "xlsx")?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cached_formulas_are_invalidated_and_untouched_members_are_preserved() -> Result<()> {
        use calamine::DataType;
        use rust_xlsxwriter::{Format, Formula, Workbook};
        let dir = tempfile::tempdir()?;
        let original = dir.path().join("before.xlsx");
        let mut book = Workbook::new();
        let sheet = book.add_worksheet();
        sheet
            .set_name("Site")?
            .write_string(0, 0, "Quantity")?
            .write_number(1, 0, 12)?
            .write_formula(1, 1, Formula::new("=A2*2").set_result("24"))?
            .merge_range(2, 1, 2, 2, "merged", &Format::new())?;
        book.add_worksheet()
            .set_name("Archive")?
            .write_string(0, 0, "unchanged")?;
        book.save(&original)?;
        let old = std::fs::read(&original)?;
        let change = json!({"sheet":"Site","cell":"A2","expected":12,"value":17});
        let bytes = run(&original, std::slice::from_ref(&change))?;
        ensure!(std::fs::read(&original)? == old, "source overwritten");
        let mut result = Xlsx::new(Cursor::new(&bytes))?;
        assert_eq!(
            result
                .worksheet_range("Site")?
                .get_value((1, 0))
                .unwrap()
                .as_f64(),
            Some(17.0)
        );
        let mut checked = zip::ZipArchive::new(Cursor::new(&bytes))?;
        let mut prior = zip::ZipArchive::new(Cursor::new(&old))?;
        for name in [
            "xl/styles.xml",
            "xl/worksheets/sheet2.xml",
            "xl/sharedStrings.xml",
        ] {
            let mut x = vec![];
            let mut y = vec![];
            checked.by_name(name)?.read_to_end(&mut x)?;
            prior.by_name(name)?.read_to_end(&mut y)?;
            assert_eq!(x, y, "{name}");
        }
        let mut raw = String::new();
        checked
            .by_name("xl/worksheets/sheet1.xml")?
            .read_to_string(&mut raw)?;
        let tree = xml(&raw)?;
        let formula = tree
            .descendants()
            .find(|n| n.attribute("r") == Some("B2"))
            .unwrap();
        assert!(formula.children().any(|n| tag(n, "f")));
        assert!(!formula.children().any(|n| tag(n, "v")));
        for (address, expected, value, is_formula) in [
            ("A2", json!(true), json!(1), false),
            ("C3", Value::Null, json!(1), false),
            ("A2", json!(12), json!("=SUM(B2)"), true),
            ("A2", json!(12), json!("=NOT_ALLOWED(B2)"), true),
        ] {
            let request = json!({"sheet":"Site","cell":address,"expected":expected,"value":value,"formula":is_formula});
            assert!(run(&original, &[request]).is_err(), "{address}");
        }
        Ok(())
    }
}
