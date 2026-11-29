//! Replace exactly one authorised OOXML text run while copying other package members verbatim.
use super::*;
use std::io::Write;
const SPACE: &str = "http://www.w3.org/XML/1998/namespace";

fn run_xml(raw: &str, ns: &str, index: usize, expected: &str, replacement: &str) -> Result<String> {
    let doc = xml(raw)?;
    let node = doc
        .descendants()
        .filter(|n| n.has_tag_name((ns, "t")))
        .nth(index)
        .context("unknown text run")?;
    ensure!(
        node.children().all(|n| n.is_text()) && node.text().unwrap_or("") == expected,
        "source run changed"
    );
    let range = node.range();
    let fragment = &raw[range.clone()];
    let mut quote = None;
    let end = fragment
        .char_indices()
        .find_map(|(pos, c)| {
            if quote == Some(c) {
                quote = None;
            } else if quote.is_none() {
                if c == '>' {
                    return Some(pos);
                }
                if c == '"' || c == '\'' {
                    quote = Some(c);
                }
            }
            None
        })
        .context("invalid text tag")?;
    let start_tag = fragment[..end].trim_end().trim_end_matches('/');
    let qname = start_tag
        .strip_prefix('<')
        .context("invalid text tag")?
        .split_whitespace()
        .next()
        .context("unknown text element")?;
    let mut open = start_tag.to_string();
    if let Some(space) = node.attribute_node((SPACE, "space")) {
        let pos = space.range_value();
        open.replace_range(pos.start - range.start..pos.end - range.start, "preserve");
    } else {
        open.push_str(" xml:space=\"preserve\"");
    }
    let escaped = replacement
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let mut output = raw.to_string();
    output.replace_range(range, &format!("{open}>{escaped}</{qname}>"));
    let verified = xml(&output)?;
    ensure!(
        verified
            .descendants()
            .filter(|n| n.has_tag_name((ns, "t")))
            .nth(index)
            .is_some_and(|n| n.text().unwrap_or("") == replacement
                && n.attribute((SPACE, "space")) == Some("preserve")),
        "edited run failed verification"
    );
    Ok(output)
}
pub(super) fn run(file: &Path, ext: &str, args: &Value) -> Result<Vec<u8>> {
    ensure!(matches!(ext, "docx" | "pptx"), "unsupported source format");
    let location = args["location"].as_str().context("missing location")?;
    let expected = args["expected"].as_str().context("missing expected text")?;
    let replacement = args["replacement"]
        .as_str()
        .filter(|v| !v.chars().any(char::is_control))
        .context("invalid replacement")?;
    let (part, position) = location
        .rsplit_once("#t:")
        .context("invalid run location")?;
    let index: usize = position.parse()?;
    let mut parts = validate(File::open(file)?, ext)?;
    let raw = parts.remove(part).context("unsupported part")?;
    let changed = run_xml(
        &raw,
        if ext == "docx" { W } else { A },
        index,
        expected,
        replacement,
    )?;
    let mut archive = zip::ZipArchive::new(File::open(file)?)?;
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        if entry.name()?.as_ref() == part {
            let mut options =
                zip::write::SimpleFileOptions::default().compression_method(entry.compression());
            if let Some(mode) = entry.unix_mode() {
                options = options.unix_permissions(mode);
            }
            if let Some(time) = entry.last_modified() {
                options = options.last_modified_time(time);
            }
            out.start_file(part, options)?;
            out.write_all(changed.as_bytes())?;
        } else {
            out.raw_copy_file(entry)?;
        }
    }
    let bytes = out.finish()?.into_inner();
    ensure!(bytes.len() <= 20_000_000, "output exceeds limit");
    let checked = validate(Cursor::new(&bytes), ext)?;
    ensure!(
        checked.get(part) == Some(&changed),
        "edited package failed verification"
    );
    Ok(bytes)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_neighbouring_runs_and_escapes_text() {
        let raw = format!(
            r#"<w:p xmlns:w="{W}"><w:r><w:t xml:space='default'>A&amp;B</w:t></w:r><w:r><w:t/></w:r></w:p>"#
        );
        let updated = run_xml(&raw, W, 0, "A&B", " <文> ").unwrap();
        assert!(updated.contains("<w:t xml:space='preserve'> &lt;文&gt; </w:t>"));
        assert!(updated.contains("<w:r><w:t/></w:r>"));
        let empty = run_xml(&updated, W, 1, "", "終").unwrap();
        assert!(empty.contains(">終</w:t>"));
        assert!(run_xml(&empty, W, 0, "A&B", "invalid").is_err());
    }
}
