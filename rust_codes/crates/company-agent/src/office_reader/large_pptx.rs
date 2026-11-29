//! Text-only inspection of media-heavy presentations in the isolated reader.
use super::{part_number, retain, visit_part, xml, A, MAX_LARGE_PPTX_BYTES, OFFICE_NOTICE};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Read, Seek, SeekFrom},
};
use zip::ZipArchive;

const P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const OFFICE_REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const TYPES: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
const MAIN_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml";
const MAX_ENTRIES: usize = 16_384;
const MAX_PART: u64 = 4 * 1024 * 1024;
const MAX_XML: usize = 48 * 1024 * 1024;

// PowerPoint saves ordinary, single-volume ZIP packages. Verify the directory bounds before
// asking the ZIP library to allocate its index. ZIP64 and commented packages are not needed here.
fn directory(file: &mut File) -> Result<(usize, u64)> {
    let len = file.metadata()?.len();
    ensure!(
        (22..=MAX_LARGE_PPTX_BYTES).contains(&len),
        "unsupported presentation size"
    );
    file.seek(SeekFrom::End(-22))?;
    let mut end = [0; 22];
    file.read_exact(&mut end)?;
    ensure!(
        &end[..8] == b"PK\x05\x06\0\0\0\0" && end[20..22] == [0, 0],
        "unsupported ZIP directory"
    );
    let entries = usize::from(u16::from_le_bytes([end[10], end[11]]));
    let size = u64::from(u32::from_le_bytes(end[12..16].try_into()?));
    let offset = u64::from(u32::from_le_bytes(end[16..20].try_into()?));
    ensure!(
        end[8..10] == end[10..12]
            && (1..=MAX_ENTRIES).contains(&entries)
            && size <= 8 * 1024 * 1024
            && size >= entries as u64 * 46
            && offset + size == len - 22,
        "unsupported ZIP directory bounds"
    );
    Ok((entries, offset))
}

fn part(archive: &mut ZipArchive<File>, name: &str, budget: &mut usize) -> Result<String> {
    let mut entry = archive.by_name(name)?;
    let size = usize::try_from(entry.size())?;
    ensure!(
        size <= MAX_PART as usize
            && size <= *budget
            && entry.compressed_size() <= MAX_PART + 65_536,
        "presentation XML exceeds the text inspection limit"
    );
    let mut text = String::new();
    entry
        .by_ref()
        .take(size as u64 + 1)
        .read_to_string(&mut text)?;
    ensure!(text.len() == size, "presentation part size mismatch");
    *budget -= size;
    Ok(text)
}

fn slide_order(archive: &mut ZipArchive<File>, budget: &mut usize) -> Result<Vec<String>> {
    let root = part(archive, "_rels/.rels", budget)?;
    let doc = xml(&root)?;
    let office = format!("{OFFICE_REL}/officeDocument");
    let mut main = doc
        .root_element()
        .children()
        .filter(|n| n.has_tag_name((REL, "Relationship")) && n.attribute("Type") == Some(&office));
    let link = main
        .next()
        .context("missing main presentation relationship")?;
    ensure!(
        doc.root_element().has_tag_name((REL, "Relationships"))
            && main.next().is_none()
            && link
                .attribute("TargetMode")
                .is_none_or(|m| m.eq_ignore_ascii_case("internal"))
            && matches!(
                link.attribute("Target"),
                Some("ppt/presentation.xml" | "/ppt/presentation.xml")
            ),
        "unsupported main presentation target"
    );
    let types = part(archive, "[Content_Types].xml", budget)?;
    let doc = xml(&types)?;
    let mut main = doc.root_element().children().filter(|n| {
        n.has_tag_name((TYPES, "Override"))
            && n.attribute("PartName") == Some("/ppt/presentation.xml")
    });
    ensure!(
        doc.root_element().has_tag_name((TYPES, "Types"))
            && main.next().and_then(|n| n.attribute("ContentType")) == Some(MAIN_TYPE)
            && main.next().is_none(),
        "unsupported presentation content type"
    );
    let rels = part(archive, "ppt/_rels/presentation.xml.rels", budget)?;
    let doc = xml(&rels)?;
    ensure!(
        doc.root_element().has_tag_name((REL, "Relationships")),
        "invalid presentation relationships"
    );
    let slide_type = format!("{OFFICE_REL}/slide");
    let mut slides = HashMap::new();
    let mut ids = HashSet::new();
    for link in doc
        .root_element()
        .children()
        .filter(|n| n.has_tag_name((REL, "Relationship")))
    {
        let id = link.attribute("Id").context("missing relationship ID")?;
        ensure!(
            !id.is_empty() && ids.insert(id),
            "duplicate presentation relationship"
        );
        if link.attribute("Type") != Some(&slide_type) {
            continue;
        }
        ensure!(
            link.attribute("TargetMode")
                .is_none_or(|m| m.eq_ignore_ascii_case("internal")),
            "external slide reference"
        );
        let target = link.attribute("Target").context("missing slide target")?;
        let name = target
            .strip_prefix('/')
            .map(str::to_owned)
            .unwrap_or_else(|| format!("ppt/{target}"));
        let number = part_number(&name, "ppt/slides/slide").context("invalid slide target")?;
        ensure!(number.parse::<u32>()? > 0, "invalid slide number");
        slides.insert(id, name);
    }
    let pres = part(archive, "ppt/presentation.xml", budget)?;
    let doc = xml(&pres)?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name((P, "presentation")),
        "invalid presentation"
    );
    let list = root
        .children()
        .find(|n| n.has_tag_name((P, "sldIdLst")))
        .context("missing slide list")?;
    let mut seen = HashSet::new();
    let mut order = Vec::new();
    for node in list.children().filter(|n| n.has_tag_name((P, "sldId"))) {
        let key = node
            .attribute((OFFICE_REL, "id"))
            .context("unknown slide relationship")?;
        let name = slides.get(key).context("missing slide relationship")?;
        ensure!(
            seen.insert(name) && order.len() < 2000,
            "duplicate or excessive slides"
        );
        order.push(name.clone());
    }
    ensure!(!order.is_empty(), "empty presentation");
    Ok(order)
}

pub(super) fn read(mut file: File, start: usize, limit: usize) -> Result<Value> {
    let (entries, offset) = directory(&mut file)?;
    let mut archive = ZipArchive::new(file)?;
    ensure!(
        archive.len() == entries
            && archive.offset() == 0
            && archive.central_directory_start() == offset,
        "duplicate or ambiguous ZIP entries"
    );
    let mut names = HashSet::new();
    for index in 0..entries {
        let entry = archive.by_index_data(index)?;
        let name = entry.name()?;
        let low = name.to_ascii_lowercase();
        ensure!(
            !entry.encrypted()
                && !entry.is_symlink()
                && name.len() <= 1024
                && !name.starts_with('/')
                && !name.contains(['\\', '\0'])
                && !name.split('/').any(|p| p == ".." || p == ".")
                && !low.contains("vbaproject")
                && !low.contains("/activex/")
                && !low.contains("/embeddings/")
                && !low.starts_with("_xmlsignatures/")
                && names.insert(low),
            "unsupported presentation package"
        );
    }
    ensure!(
        !archive.has_overlapping_entries()?,
        "overlapping presentation parts"
    );
    let mut budget = MAX_XML;
    let order = slide_order(&mut archive, &mut budget)?;
    let mut blocks = Vec::new();
    let mut chars = 2;
    let mut full = false;
    let mut total = 0;
    for name in &order {
        let raw = part(&mut archive, name, &mut budget)?;
        let doc = xml(&raw)?;
        ensure!(
            doc.root_element().has_tag_name((P, "sld")),
            "invalid slide XML"
        );
        visit_part(
            name,
            &doc,
            A,
            start,
            limit,
            &mut total,
            |part, index, text, runs| {
                if !full {
                    full = !retain(
                        &mut blocks,
                        &mut chars,
                        json!({"location":format!("{part}#p:{index}"),"text":text,"runs":runs}),
                    )?;
                }
                Ok(())
            },
        )?;
    }
    let end = start.saturating_add(blocks.len());
    Ok(
        json!({"blocks":blocks,"total_blocks":total,"next_start":(end<total).then_some(end),"notice":format!("{OFFICE_NOTICE} 大型簡報僅解析投影片文字；未讀取圖片、影音及講者備忘稿。")}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, path::Path};
    use zip::{write::SimpleFileOptions, ZipWriter};

    fn deck(path: &Path, target: &str) -> Result<()> {
        let mut out = ZipWriter::new(File::create(path)?);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let rel = "http://schemas.openxmlformats.org/package/2006/relationships";
        out.start_file("_rels/.rels", opts)?;
        write!(
            out,
            r#"<Relationships xmlns="{rel}"><Relationship Id="main" Target="ppt/presentation.xml" Type="{OFFICE_REL}/officeDocument"/></Relationships>"#
        )?;
        out.start_file("[Content_Types].xml", opts)?;
        write!(
            out,
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/ppt/presentation.xml" ContentType="{MAIN_TYPE}"/></Types>"#
        )?;
        out.start_file("ppt/_rels/presentation.xml.rels", opts)?;
        write!(
            out,
            r#"<Relationships xmlns="{rel}"><Relationship Id="one" Target="{target}" Type="{OFFICE_REL}/slide"/><Relationship Id="two" Target="slides/slide2.xml" Type="{OFFICE_REL}/slide"/></Relationships>"#
        )?;
        out.start_file("ppt/presentation.xml", opts)?;
        write!(
            out,
            r#"<p:presentation xmlns:p="{P}" xmlns:r="{OFFICE_REL}"><p:sldIdLst><p:sldId r:id="two"/><p:sldId r:id="one"/></p:sldIdLst></p:presentation>"#
        )?;
        for (i, text) in [(1, "First"), (2, "Second")] {
            out.start_file(format!("ppt/slides/slide{i}.xml"), opts)?;
            write!(
                out,
                r#"<p:sld xmlns:p="{P}" xmlns:a="{A}"><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:sld>"#
            )?;
        }
        out.start_file("ppt/media/video.bin", opts)?;
        out.write_all(b"unused-media")?;
        out.finish()?;
        Ok(())
    }

    #[test]
    fn paginates_in_presentation_order_without_inflating_media() -> Result<()> {
        let f = tempfile::NamedTempFile::new()?;
        deck(f.path(), "slides/slide1.xml")?;
        // Bad media CRC is observable if the unused entry is inflated.
        let mut bytes = std::fs::read(f.path())?;
        let i = bytes
            .windows(12)
            .position(|w| w == b"unused-media")
            .unwrap();
        bytes[i] ^= 1;
        std::fs::write(f.path(), bytes)?;
        let page = read(File::open(f.path())?, 0, 1)?;
        assert_eq!(page["blocks"][0]["text"], "Second");
        assert_eq!(page["total_blocks"], 2);
        assert_eq!(page["next_start"], 1);
        assert_eq!(
            read(File::open(f.path())?, 1, 1)?["blocks"][0]["text"],
            "First"
        );
        Ok(())
    }

    #[test]
    fn rejects_non_slide_targets_and_files_over_the_download_limit() -> Result<()> {
        let f = tempfile::NamedTempFile::new()?;
        deck(f.path(), "../other.xml")?;
        assert!(read(File::open(f.path())?, 0, 1).is_err());
        f.as_file().set_len(MAX_LARGE_PPTX_BYTES + 1)?;
        assert!(read(File::open(f.path())?, 0, 1).is_err());
        Ok(())
    }
}
