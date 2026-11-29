//! Bounded structural inspection of one drawing inside the company Agent's offline sandbox.
mod draft;
use acadrust::{CadDocument, DwgReader, DxfReader, entities::EntityType, types::Vector3};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{Cursor, Read},
};
use unicode_casefold::UnicodeCaseFold;
fn point(p: Vector3) -> Value {
    json!([p.x, p.y, p.z])
}
fn inspect(doc: &CadDocument, args: &Value) -> Result<Value> {
    let view = args["view"].as_str().unwrap_or("summary");
    let query = args["query"]
        .as_str()
        .unwrap_or("")
        .case_fold()
        .collect::<String>();
    let start = args["start"].as_u64().unwrap_or(0) as usize;
    let limit = args["limit"].as_u64().unwrap_or(10) as usize;
    let count = doc.entities().count();
    ensure!(
        count <= 200000
            && start <= 200000
            && (1..=10).contains(&limit)
            && query.chars().count() <= 100
            && matches!(view, "summary" | "layers" | "entities" | "texts"),
        "invalid drawing inspection"
    );
    let mut rows = Vec::new();
    let mut matched = 0;
    let mut clipped = false;
    let mut add = |mut row: Value| {
        if !query.is_empty()
            && !row
                .to_string()
                .case_fold()
                .collect::<String>()
                .contains(&query)
        {
            return;
        }
        if matched >= start && rows.len() < limit {
            if let Some(text) = row["text"].as_str().filter(|s| s.chars().count() > 1000) {
                row["text"] = json!(text.chars().take(1000).collect::<String>());
                clipped = true;
            }
            rows.push(row)
        }
        matched += 1;
    };
    let mut types = BTreeMap::new();
    let mut unknown = 0;
    let mut owners = HashMap::new();
    let mut refs = Vec::new();
    for block in doc.block_records.iter() {
        for h in &block.entity_handles {
            owners.insert(*h, block.name.as_str());
        }
        if block.flags.is_xref || block.flags.is_xref_overlay {
            refs.push(&block.name);
        }
    }
    let blocks: HashMap<_, _> = doc
        .block_records
        .iter()
        .map(|r| (r.handle, r.name.as_str()))
        .collect();
    if view == "layers" {
        for layer in doc.layers.iter() {
            add(json!({"name":layer.name}));
        }
    }
    for entity in doc.entities() {
        let base = entity.common();
        let kind = entity.as_entity().entity_type();
        *types.entry(kind).or_insert(0usize) += 1;
        if matches!(
            kind,
            "ACAD_PROXY_ENTITY" | "ACAD_TABLE" | "BODY" | "REGION" | "3DSOLID"
        ) || matches!(entity, EntityType::Unknown(_))
        {
            unknown += 1;
        }
        if !matches!(view, "texts" | "entities") {
            continue;
        }
        let block = owners
            .get(&base.handle)
            .copied()
            .or_else(|| blocks.get(&base.owner_handle).copied())
            .unwrap_or("");
        let mut row = json!({"handle":format!("{:X}",base.handle),"type":kind,"layer":base.layer,"block":block,"text":""});
        match entity {
            EntityType::Text(e) => {
                row["text"] = json!(e.value);
                row["position"] = point(e.insertion_point);
            }
            EntityType::MText(e) => {
                row["text"] = json!(e.value);
                row["position"] = point(e.insertion_point);
            }
            EntityType::AttributeEntity(e) => {
                row["text"] = json!(e.value);
            }
            EntityType::AttributeDefinition(e) => {
                row["text"] = json!(e.default_value);
            }
            EntityType::Line(e) => {
                row["start"] = point(e.start);
                row["end"] = point(e.end);
            }
            EntityType::Circle(e) => {
                row["position"] = point(e.center);
                row["radius"] = json!(e.radius);
            }
            _ => {}
        }
        if view == "entities" || row["text"] != "" {
            add(row);
        }
    }
    let next = (start + rows.len() < matched).then_some(start + rows.len());
    Ok(
        json!({"engine":"acadrust 0.6.8","format":doc.version.to_dxf_string(),"units":doc.header.insertion_units,"entity_count":count,"entity_types":types,"layer_count":doc.layers.len(),"block_count":doc.block_records.len(),"rows":rows,"total_matches":matched,"next_start":next,"text_truncated":clipped,"unknown_entity_count":unknown,"external_reference_count":refs.len(),"external_references":refs.into_iter().take(20).collect::<Vec<_>>(),"full_drawing_verified":false,"can_rewrite_dwg":false,"notice":"CAD 僅結構分析；未知物件、外參和字型可能不完整。不得據此宣稱已驗證整張施工圖或工程安全。"}),
    )
}
fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let source = args.next().context("missing input")?;
    let format = args.next().context("missing format")?;
    if matches!(format.as_str(), "create" | "edit") {
        use std::io::Write;
        let request = args.next().context("missing private request")?;
        ensure!(args.next().is_none(), "too many arguments");
        let mut raw = Vec::new();
        File::open(request)?.take(1_000_001).read_to_end(&mut raw)?;
        ensure!(raw.len() <= 1_000_000, "oversize request");
        let req: Value = serde_json::from_slice(&raw)?;
        let mut bytes = vec![];
        if format == "edit" {
            File::open(source)?
                .take(20_000_001)
                .read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= 20_000_000, "oversize source");
        }
        std::io::stdout()
            .lock()
            .write_all(&draft::render(&bytes, &req, &format)?)?;
        return Ok(());
    }
    let q: Value = serde_json::from_str(&args.next().context("missing selection")?)?;
    ensure!(args.next().is_none(), "too many arguments");
    let mut data = Vec::new();
    File::open(source)?
        .take(20_000_001)
        .read_to_end(&mut data)?;
    ensure!(
        !data.is_empty() && data.len() <= 20_000_000,
        "drawing exceeds size limit"
    );
    let doc = match format.as_str() {
        "dxf" => DxfReader::from_reader(Cursor::new(data))?.read()?,
        "dwg" => {
            ensure!(
                matches!(
                    data.get(..6),
                    Some(
                        b"AC1014"
                            | b"AC1015"
                            | b"AC1018"
                            | b"AC1021"
                            | b"AC1024"
                            | b"AC1027"
                            | b"AC1032"
                    )
                ),
                "unsupported DWG version"
            );
            DwgReader::from_stream(Cursor::new(data)).read()?
        }
        _ => anyhow::bail!("unknown drawing format"),
    };
    println!("{}", inspect(&doc, &q)?);
    Ok(())
}
