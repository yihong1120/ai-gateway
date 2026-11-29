//! New drawings use model space. Editing substitutes a single UTF-8 value in a verified flat DXF.
use acadrust::{
    CadDocument, Circle, DxfReader, DxfVersion, DxfWriter, EntityType, Layer, Line, Text, Vector3,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{io::Cursor, ops::Range};

fn number(v: &Value, min: f64, max: f64) -> Result<f64> {
    v.as_f64()
        .filter(|n| n.is_finite() && (min..=max).contains(n))
        .context("invalid dimension")
}
fn point(v: &Value) -> Result<Vector3> {
    let xy = v
        .as_array()
        .filter(|p| p.len() == 2)
        .context("invalid point")?;
    Ok(Vector3::new(
        number(&xy[0], -1e9, 1e9)?,
        number(&xy[1], -1e9, 1e9)?,
        0.0,
    ))
}
fn simple_text(s: &str, max: usize) -> bool {
    s.chars().count() <= max && !s.chars().any(char::is_control)
}
fn read(bytes: &[u8]) -> Result<CadDocument> {
    Ok(DxfReader::from_reader(Cursor::new(bytes.to_vec()))?.read()?)
}
fn create(q: &Value) -> Result<Vec<u8>> {
    let rows = q["entities"]
        .as_array()
        .filter(|r| (1..=500).contains(&r.len()))
        .context("invalid entity count")?;
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    // The AC1032 constructor includes a standard TABLESTYLE. A drawing made
    // only of lines, circles and text does not use it. Omit it on creation so
    // that our own drafts also qualify for the restricted exact-edit contract.
    let defaults = doc
        .objects
        .iter()
        .filter_map(|(id, object)| {
            matches!(object, acadrust::objects::ObjectType::TableStyle(_)).then_some(*id)
        })
        .collect::<Vec<_>>();
    for id in defaults {
        doc.objects.remove(&id);
        for object in doc.objects.values_mut() {
            if let acadrust::objects::ObjectType::Dictionary(dict) = object {
                dict.entries.retain(|(_, handle)| *handle != id);
            }
        }
    }
    doc.header.insertion_units = match q["units"].as_str() {
        Some("mm") => 4,
        Some("m") => 6,
        _ => bail!("invalid units"),
    };
    for row in rows {
        let layer = row["layer"].as_str().unwrap_or("0");
        ensure!(
            !layer.trim().is_empty()
                && simple_text(layer, 80)
                && !layer.contains(['<', '>', '/', '\\', '"', ':', ';', '?', '*', '|', '=', ',']),
            "invalid layer"
        );
        if !doc.layers.contains(layer) {
            doc.layers.add(Layer::new(layer))?
        }
        let start = point(&row["point"])?;
        let mut entity = match row["kind"].as_str() {
            Some("line") => {
                let end = point(&row["end"])?;
                ensure!(start != end, "zero length line");
                EntityType::Line(Line::from_points(start, end))
            }
            Some("circle") => {
                let radius = number(&row["radius"], 0.0, 1e9)?;
                ensure!(radius > 0.0, "zero radius");
                EntityType::Circle(Circle::from_center_radius(start, radius))
            }
            Some("text") => {
                let value = row["text"].as_str().context("missing text")?;
                ensure!(
                    simple_text(value, 500) && !value.trim().is_empty(),
                    "invalid text"
                );
                let mut entity = Text::new();
                entity.height = if let Some(h) = row.get("height") {
                    number(h, 0.0, 1e6)?
                } else {
                    2.5
                };
                ensure!(entity.height > 0.0, "zero text height");
                entity.insertion_point = start;
                entity.value = value.into();
                EntityType::Text(entity)
            }
            _ => bail!("unknown entity"),
        };
        entity.common_mut().layer = layer.to_owned();
        doc.add_entity(entity)?;
    }
    let bytes = DxfWriter::new(&doc).write_to_vec()?;
    let reopened = read(&bytes)?;
    ensure!(
        reopened.version == doc.version
            && reopened.header.insertion_units == doc.header.insertion_units
            && reopened.entities().count() == rows.len()
            && reopened.audit().error_count() == 0,
        "drawing verification failed"
    );
    Ok(bytes)
}

const RECORDS: &[&str] = &[
    "LINE",
    "CIRCLE",
    "ARC",
    "LWPOLYLINE",
    "TEXT",
    "MTEXT",
    "POINT",
    "ACDBDICTIONARYWDFLT",
    "ACDBPLACEHOLDER",
    "DICTIONARY",
    "DICTIONARYVAR",
    "LAYOUT",
    "MATERIAL",
    "MLEADERSTYLE",
    "MLINESTYLE",
    "SECTION",
    "ENDSEC",
    "EOF",
    "TABLE",
    "ENDTAB",
    "BLOCK",
    "ENDBLK",
    "VPORT",
    "LTYPE",
    "LAYER",
    "STYLE",
    "VIEW",
    "UCS",
    "APPID",
    "DIMSTYLE",
    "BLOCK_RECORD",
    "CLASS",
];
const GEOMETRY: &[&str] = &[
    "LINE",
    "CIRCLE",
    "ARC",
    "LWPOLYLINE",
    "TEXT",
    "MTEXT",
    "POINT",
];
#[derive(Default)]
struct Record<'a> {
    kind: &'a str,
    handle: Option<&'a str>,
    value: Option<(&'a str, Range<usize>)>,
}
fn matching(r: &Record, target: u64, expected: &str) -> Result<Option<Range<usize>>> {
    if r.kind != "TEXT" || r.handle.and_then(|h| u64::from_str_radix(h, 16).ok()) != Some(target) {
        return Ok(None);
    }
    let (value, range) = r.value.as_ref().context("missing entity text")?;
    ensure!(*value == expected, "text differs");
    Ok(Some(range.clone()))
}
fn edit(bytes: &[u8], req: &Value) -> Result<Vec<u8>> {
    let raw = std::str::from_utf8(bytes)?;
    let handle = req["handle"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 16)
        .context("invalid handle")?;
    let target = u64::from_str_radix(handle, 16)?;
    let expected = req["expected"]
        .as_str()
        .filter(|v| !v.is_empty() && simple_text(v, 1000))
        .context("invalid expected text")?;
    let replacement = req["replacement"]
        .as_str()
        .filter(|v| simple_text(v, 1000))
        .context("invalid replacement")?;
    let doc = read(bytes)?;
    ensure!(
        doc.version == DxfVersion::AC1032
            && doc.entities().count() <= 200_000
            && doc.audit().error_count() == 0,
        "invalid source drawing"
    );
    for block in doc.block_records.iter() {
        ensure!(
            !block.flags.is_xref
                && !block.flags.is_xref_overlay
                && (block.name.eq_ignore_ascii_case("*Model_Space")
                    || block.entity_handles.is_empty()),
            "unsupported block"
        );
    }
    let mut lines = raw.split_inclusive('\n');
    let mut offset = 0usize;
    let mut record = Record::default();
    let mut selected = None;
    let mut block_name = None;
    let mut inside_block = false;
    while let Some(code_line) = lines.next() {
        let code: u16 = code_line.trim().parse()?;
        let line = lines.next().context("incomplete tag")?;
        let pos = offset + code_line.len();
        offset = pos + line.len();
        let value = line.trim_end_matches('\n').trim_end_matches('\r');
        if code == 0 {
            if let Some(range) = matching(&record, target, expected)? {
                ensure!(selected.replace(range).is_none(), "duplicate handle")
            }
            let kind = value.trim();
            ensure!(
                RECORDS.contains(&kind),
                "unsupported original record {kind}"
            );
            if kind == "BLOCK" {
                inside_block = true;
                block_name = None
            }
            if kind == "ENDBLK" {
                inside_block = false;
                block_name = None
            }
            if inside_block && GEOMETRY.contains(&kind) {
                ensure!(
                    block_name.is_some_and(|s: &str| s.eq_ignore_ascii_case("*Model_Space")),
                    "non-model block geometry"
                )
            }
            record = Record {
                kind,
                ..Default::default()
            };
        } else if record.kind == "BLOCK" && code == 2 {
            block_name = Some(value)
        } else if record.kind == "BLOCK" && code == 70 {
            ensure!(value.trim().parse::<i32>()? & 12 == 0, "xref block")
        } else if GEOMETRY.contains(&record.kind) {
            ensure!(
                code < 1000
                    && code != 102
                    && code != 360
                    && !(code == 67 && value.trim() != "0")
                    && !(code == 410 && !value.trim().eq_ignore_ascii_case("Model")),
                "unsupported entity data"
            );
            if code == 5 {
                ensure!(
                    record.handle.replace(value.trim()).is_none(),
                    "duplicate entity handle tag"
                )
            }
            if record.kind == "TEXT" && code == 1 {
                ensure!(
                    record
                        .value
                        .replace((value, pos..pos + value.len()))
                        .is_none(),
                    "duplicate text tag"
                )
            }
        }
    }
    ensure!(record.kind == "EOF", "missing EOF");
    let range = selected.context("no matching text entity")?;
    let mut output = raw.to_owned();
    output.replace_range(range, replacement);
    let reopened = read(output.as_bytes())?;
    ensure!(reopened.entities().count()==doc.entities().count() && reopened.entities().any(|e|matches!(e,EntityType::Text(t) if format!("{:X}",t.common.handle)==format!("{target:X}") && t.value==replacement)) && reopened.audit().error_count()==0,"replacement verification failed");
    Ok(output.into_bytes())
}
pub fn render(source: &[u8], args: &Value, op: &str) -> Result<Vec<u8>> {
    let bytes = match op {
        "create" => create(args)?,
        "edit" => edit(source, args)?,
        _ => bail!("unknown operation"),
    };
    ensure!(
        !bytes.is_empty() && bytes.len() <= 20_000_000,
        "invalid output size"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn create_and_edit_preserves_every_other_byte() {
        let input = json!({"units":"mm","entities":[{"kind":"line","point":[0,0],"end":[2,4]},{"kind":"text","point":[2,4],"layer":"標示","text":"原始標記"}]});
        let source = create(&input).unwrap();
        let doc = read(&source).unwrap();
        let target = doc
            .entities()
            .find_map(|e| match e {
                EntityType::Text(t) => Some(format!("{:X}", t.common.handle)),
                _ => None,
            })
            .unwrap();
        let request = json!({"handle":target,"expected":"原始標記","replacement":"已審標記"});
        let edited = edit(&source, &request).unwrap();
        let original = std::str::from_utf8(&source).unwrap();
        assert_eq!(
            std::str::from_utf8(&edited).unwrap(),
            original.replacen("原始標記", "已審標記", 1)
        );
        assert!(edit(&edited, &request).is_err());
        let unknown = original.replace("ENDSEC", "UNSUPPORTED_ENTITY");
        assert!(edit(unknown.as_bytes(), &request).is_err());
    }
    #[test]
    fn validates_user_geometry_and_text_boundaries() {
        for row in [
            json!({"kind":"line","point":[1,2],"end":[1,2]}),
            json!({"kind":"circle","point":[1,2],"radius":0}),
            json!({"kind":"text","point":[0,0],"text":"x\ny"}),
        ] {
            assert!(create(&json!({"units":"mm","entities":[row]})).is_err());
        }
    }
}
