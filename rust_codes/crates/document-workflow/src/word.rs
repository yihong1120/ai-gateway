//! Editable Word export with original page backgrounds and positioned text.
use crate::{
    Result, invalid,
    ocr::{ReadSettings, chunk_file, paddle_endpoint, poppler, read_chunk},
};
use roxmltree::Node;
use serde_json::Value;
use std::{
    fmt::Write as _,
    fs::File,
    io::{BufReader, Cursor, Seek, Write},
    path::Path,
    time::Duration,
};
use unicode_width::UnicodeWidthChar;
use zip::{ZipWriter, write::SimpleFileOptions};

#[derive(serde::Serialize, serde::Deserialize)]
struct Line {
    text: String,
    bbox: [f64; 4],
}
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Page {
    poppler_text: bool,
    width: f64,
    height: f64,
    lines: Vec<Line>,
}

fn attr(node: Node, name: &str) -> Result<f64> {
    node.attribute(name)
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite())
        .ok_or_else(|| invalid("Invalid PDF text geometry."))
}

async fn native(path: &Path) -> Result<Vec<Page>> {
    let data = poppler(
        "pdftotext",
        &[
            "-cropbox".as_ref(),
            "-bbox-layout".as_ref(),
            path.as_os_str(),
            "-".as_ref(),
        ],
        30,
    )
    .await?;
    let doc = roxmltree::Document::parse_with_options(
        std::str::from_utf8(&data)?,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )?;
    let mut pages = Vec::new();
    for page in doc.descendants().filter(|n| n.has_tag_name("page")) {
        let (width, height) = (attr(page, "width")?, attr(page, "height")?);
        if width <= 0.0 || height <= 0.0 {
            return Err(invalid("Invalid PDF size."));
        }
        let mut lines = Vec::new();
        for line in page.descendants().filter(|n| n.has_tag_name("line")) {
            let text = line
                .children()
                .filter(|n| n.has_tag_name("word"))
                .filter_map(|n| n.text())
                .collect::<Vec<_>>()
                .join(" ");
            if !text.trim().is_empty() {
                lines.push(Line {
                    text,
                    bbox: [
                        attr(line, "xMin")?,
                        attr(line, "yMin")?,
                        attr(line, "xMax")?,
                        attr(line, "yMax")?,
                    ],
                })
            }
        }
        pages.push(Page {
            poppler_text: true,
            width,
            height,
            lines,
        })
    }
    Ok(pages)
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| n.is_finite() && *n >= 0.0)
}
fn parse_spotting(body: &Value, count: usize) -> Result<Vec<Page>> {
    if body["errorCode"].as_f64() != Some(0.0) {
        return Err(invalid("GPU OCR spotting failed."));
    }
    let result = &body["result"];
    let items = result["layoutParsingResults"]
        .as_array()
        .filter(|v| v.len() == count)
        .ok_or_else(|| invalid("OCR page count mismatch."))?;
    let mut pages = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let r = &item["prunedResult"];
        if !r["page_index"].is_null() && r["page_index"].as_u64() != Some(i as u64) {
            return Err(invalid("OCR page order mismatch."));
        }
        let dimension = |key: &str| {
            number(&r[key])
                .filter(|n| *n > 0.0)
                .or_else(|| number(&result["dataInfo"]["pages"][i][key]).filter(|n| *n > 0.0))
                .ok_or_else(|| invalid("Missing OCR page dimensions."))
        };
        let (width, height) = (dimension("width")?, dimension("height")?);
        let texts = r["spotting_res"]["rec_texts"]
            .as_array()
            .ok_or_else(|| invalid("Missing OCR line text."))?;
        let polygons = r["spotting_res"]["rec_polys"]
            .as_array()
            .ok_or_else(|| invalid("Missing OCR line polygons."))?;
        let mut lines = Vec::new();
        for (s, polygon) in texts.iter().zip(polygons) {
            let Some(text) = s.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some(poly) = polygon.as_array().filter(|v| v.len() >= 3) else {
                continue;
            };
            let bbox =
                poly.iter()
                    .try_fold([f64::INFINITY, f64::INFINITY, 0.0_f64, 0.0_f64], |b, p| {
                        let (x, y) = (number(&p[0])?, number(&p[1])?);
                        Some([b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)])
                    });
            if let Some(bbox) = bbox.filter(|b| b[2] > b[0] && b[3] > b[1]) {
                lines.push(Line {
                    text: text.into(),
                    bbox,
                })
            }
        }
        pages.push(Page {
            poppler_text: false,
            width,
            height,
            lines,
        })
    }
    Ok(pages)
}

async fn spotted(path: &Path, count: usize, settings: &ReadSettings) -> Result<Vec<Page>> {
    let url = paddle_endpoint(&settings.paddle_url)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(settings.timeout_seconds))
        .build()?;
    let stride = settings.ocr_chunk_pages.min(settings.max_ocr_pages);
    let mut pages = Vec::new();
    for start in (1..=count).step_by(stride) {
        let end = (start + stride - 1).min(count);
        let dir = tempfile::tempdir()?;
        let part = if count <= stride {
            path.to_owned()
        } else {
            chunk_file(path, dir.path(), start, end).await?
        };
        let body = read_chunk(&part, settings, &client, &url, true).await?;
        pages.extend(parse_spotting(&body, end - start + 1)?)
    }
    Ok(pages)
}

struct Raster {
    w: usize,
    h: usize,
    bytes: Vec<u8>,
}

impl Raster {
    fn read(path: &Path) -> Result<Self> {
        let mut reader = png::Decoder::new(BufReader::new(File::open(path)?)).read_info()?;
        let mut bytes = vec![
            0;
            reader
                .output_buffer_size()
                .ok_or_else(|| invalid("Invalid page background size."))?
        ];
        let info = reader.next_frame(&mut bytes)?;
        if info.color_type != png::ColorType::Rgb || info.bit_depth != png::BitDepth::Eight {
            return Err(invalid("Unsupported PDF background."));
        }
        Ok(Self {
            w: info.width as usize,
            h: info.height as usize,
            bytes,
        })
    }
    fn coloured(&self, b: [f64; 4]) -> bool {
        let [x0, y0, x1, y1] = b;
        let left = (x0.round_ties_even() as usize).min(self.w - 1);
        let top = (y0.round_ties_even() as usize).min(self.h - 1);
        let right = (x1.round_ties_even() as usize).clamp(left + 1, self.w);
        let bottom = (y1.round_ties_even() as usize).clamp(top + 1, self.h);
        let mut dark = 0;
        let mut coloured = 0;
        for y in (top..bottom).step_by(((bottom - top) / 32).max(1)) {
            for x in (left..right).step_by(((right - left) / 64).max(1)) {
                let p = &self.bytes[(y * self.w + x) * 3..][..3];
                let high = *p.iter().max().unwrap();
                let low = *p.iter().min().unwrap();
                if high <= 230 {
                    dark += 1;
                    if high - low >= 50 {
                        coloured += 1
                    }
                }
            }
        }
        dark >= 8 && f64::from(coloured) >= f64::from(dark) * 0.35
    }
    fn erase(&mut self, b: [f64; 4]) {
        let [l, t, r, b] = b;
        let px = 2.0_f64.max((r - l) * 0.012);
        let py = 3.0_f64.max((b - t) * 0.1);
        let l = ((l - px) as usize).min(self.w - 1);
        let r = ((r + px) as usize).min(self.w - 1);
        let t = ((t - py) as usize).min(self.h - 1);
        let b = ((b + py) as usize).min(self.h - 1);
        for y in t..=b {
            self.bytes[(y * self.w + l) * 3..(y * self.w + r + 1) * 3].fill(255)
        }
    }
    fn encode(&self) -> Result<Vec<u8>> {
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, self.w as u32, self.h as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(&self.bytes)?;
        Ok(png)
    }
}

fn escaped(text: &str) -> String {
    text.chars().filter(|&c| matches!(c,'\t'|'\n'|'\r'|' '..='\u{D7FF}'|'\u{E000}'..='\u{FFFD}'|'\u{10000}'..='\u{10FFFF}')).collect::<String>().replace('&',"&amp;").replace('<',"&lt;").replace('>',"&gt;")
}

fn font_size(text: &str, w: f64, h: f64) -> f64 {
    let widths = text
        .lines()
        .map(|l| {
            l.chars()
                .map(|c| {
                    if c.is_whitespace() {
                        0.35
                    } else if c.width_cjk() == Some(2) {
                        1.0
                    } else {
                        0.56
                    }
                })
                .sum::<f64>()
                .max(1.0)
        })
        .collect::<Vec<_>>();
    let width = widths.iter().sum::<f64>().max(1.0);
    let lines = (width * h / (1.25 * w).max(1.0))
        .sqrt()
        .round_ties_even()
        .max(widths.len() as f64)
        .max(1.0);
    let mut horizontal = w / (width / lines).max(1.0);
    if widths.len() > 1 {
        horizontal = horizontal.min(w / widths.into_iter().fold(1.0, f64::max))
    }
    horizontal.min(h / (lines * 1.25).max(1.0)).clamp(5.5, 28.0)
}

fn twip(n: f64) -> i64 {
    (20.0 * n).round_ties_even() as i64
}
const FONTS: &str =
    r#"<w:rFonts w:ascii="DFKai-SB" w:hAnsi="DFKai-SB" w:eastAsia="DFKai-SB" w:cs="DFKai-SB"/>"#;

fn frame(text: &str, x: f64, y: f64, w: f64, h: f64) -> String {
    let font = font_size(text, w, h);
    let size = (font * 2.0).round_ties_even() as u32;
    let runs = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(|s| format!(r#"<w:t xml:space="preserve">{}</w:t>"#, escaped(s)))
        .collect::<Vec<_>>()
        .join("<w:br/>");
    format!(
        r#"<w:p><w:pPr><w:framePr w:w="{}" w:h="{}" w:hRule="exact" w:x="{}" w:y="{}" w:hAnchor="page" w:vAnchor="page" w:wrap="notBeside" w:anchorLock="1"/><w:spacing w:before="0" w:after="0" w:line="{}" w:lineRule="exact"/></w:pPr><w:r><w:rPr>{FONTS}<w:sz w:val="{size}"/><w:szCs w:val="{size}"/></w:rPr>{runs}</w:r></w:p>"#,
        twip(w),
        twip(h),
        twip(x),
        twip(y),
        twip(font * 1.1)
    )
}

fn background(i: usize, w: f64, h: f64) -> String {
    let (w, h) = (
        (w * 12700.0).round_ties_even() as i64,
        (h * 12700.0).round_ties_even() as i64,
    );
    format!(
        r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="20" w:lineRule="exact"/></w:pPr><w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="0" behindDoc="1" locked="0" layoutInCell="1" allowOverlap="1"><wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="page"><wp:posOffset>0</wp:posOffset></wp:positionH><wp:positionV relativeFrom="page"><wp:posOffset>0</wp:posOffset></wp:positionV><wp:extent cx="{w}" cy="{h}"/><wp:wrapNone/><wp:docPr id="{}" name="Page {i}"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="0" name="page{i}.png"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="img{i}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{w}" cy="{h}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:anchor></w:drawing></w:r></w:p>"#,
        9999 + i
    )
}

fn section(w: f64, h: f64) -> String {
    format!(
        r#"<w:sectPr><w:type w:val="nextPage"/><w:pgSz w:w="{}" w:h="{}"/><w:pgMar w:top="0" w:right="0" w:bottom="0" w:left="0" w:header="0" w:footer="0" w:gutter="0"/></w:sectPr>"#,
        twip(w),
        twip(h)
    )
}

fn file<W: Write + Seek>(zip: &mut ZipWriter<W>, name: &str, bytes: &[u8]) -> Result<()> {
    zip.start_file(
        name,
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
    )?;
    zip.write_all(bytes)?;
    Ok(())
}

const DOCUMENT: &str = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS: &str =
    r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#;
const TYPES: &str = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/></Types>"#;

/// Use native PDF positions by default. With spotting enabled, the trusted local
/// PaddleOCR service supplies physical-line positions for every page, including scans.
pub async fn render(path: &Path, settings: &ReadSettings, spotting: bool) -> Result<Vec<u8>> {
    build(path, settings, spotting, None).await
}

/// Read page geometries once before a shared source is split or assembled.
pub async fn layout(path: &Path, settings: &ReadSettings, spotting: bool) -> Result<Vec<Page>> {
    let pdf = tokio::fs::canonicalize(path).await?;
    let pages = admitted(&pdf, settings).await?;
    if spotting {
        spotted(&pdf, pages.len(), settings).await
    } else {
        Ok(pages)
    }
}

async fn admitted(path: &Path, settings: &ReadSettings) -> Result<Vec<Page>> {
    settings.validate()?;
    let pages = native(path).await?;
    if pages.is_empty() || (!settings.large_sources && pages.len() > settings.max_pdf_pages) {
        return Err(invalid("Invalid PDF page count."));
    }
    Ok(pages)
}

pub async fn render_layout(
    path: &Path,
    settings: &ReadSettings,
    pages: Vec<Page>,
) -> Result<Vec<u8>> {
    build(path, settings, false, Some(pages)).await
}

async fn build(
    path: &Path,
    settings: &ReadSettings,
    spotting: bool,
    selected: Option<Vec<Page>>,
) -> Result<Vec<u8>> {
    let pdf = tokio::fs::canonicalize(path).await?;
    let native = admitted(&pdf, settings).await?;
    let count = native.len();
    let physical: Vec<_> = native.iter().map(|p| (p.width, p.height)).collect();
    let layouts = match selected {
        Some(pages) => {
            if pages.len() != count
                || pages.iter().any(|p| {
                    !p.width.is_finite()
                        || !p.height.is_finite()
                        || p.width <= 0.0
                        || p.height <= 0.0
                        || p.lines
                            .iter()
                            .any(|l| l.bbox.iter().any(|v| !v.is_finite()))
                })
            {
                return Err(invalid(
                    "Selected Word page geometry does not match the PDF.",
                ));
            }
            pages
        }
        None if spotting => spotted(&pdf, count, settings).await?,
        None => native,
    };
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    file(&mut zip, "[Content_Types].xml", TYPES.as_bytes())?;
    file(&mut zip,"_rels/.rels",format!(r#"{RELS}<Relationship Id="main" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#).as_bytes())?;
    file(&mut zip,"word/styles.xml",format!(r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:rPr>{FONTS}<w:sz w:val="22"/></w:rPr></w:style></w:styles>"#).as_bytes())?;
    let mut doc = DOCUMENT.to_owned();
    let mut rels =
        format!(r#"{RELS}<Relationship Id="styles" Type="{REL}/styles" Target="styles.xml"/>"#);
    let tmp = tempfile::tempdir()?;
    let stem = tmp.path().join("page");
    let mut written = 0;
    for (offset, mut page) in layouts.into_iter().enumerate() {
        let i = offset + 1;
        let index = i.to_string();
        poppler(
            "pdftoppm",
            &[
                "-f".as_ref(),
                index.as_ref(),
                "-l".as_ref(),
                index.as_ref(),
                "-cropbox".as_ref(),
                "-r".as_ref(),
                "300".as_ref(),
                "-singlefile".as_ref(),
                "-png".as_ref(),
                pdf.as_os_str(),
                stem.as_os_str(),
            ],
            120,
        )
        .await?;
        let mut raster = Raster::read(&stem.with_extension("png"))?;
        let (mut width, mut height) = physical[offset];
        // Rotated PDFs expose the CropBox in unrotated PDF space.
        let rendered_ratio = raster.w as f64 / raster.h as f64;
        if (width / height - rendered_ratio).abs() > (height / width - rendered_ratio).abs() {
            std::mem::swap(&mut width, &mut height)
        }
        if page.poppler_text {
            // Poppler's line boxes are in displayed page coordinates even though
            // it reports the original box dimensions in its XHTML page element.
            page.width = width;
            page.height = height;
        }
        doc.push_str(&background(i, width, height));
        let mut boxes = Vec::new();
        for line in &page.lines {
            let [x0, y0, x1, y1] = line.bbox;
            let x0 = (x0 / page.width).clamp(0.0, 1.0);
            let y0 = (y0 / page.height).clamp(0.0, 1.0);
            let x1 = (x1 / page.width).clamp(0.0, 1.0);
            let y1 = (y1 / page.height).clamp(0.0, 1.0);
            let w = ((x1 - x0) * width + 2.0).min((1.0 - x0) * width);
            let h = ((y1 - y0) * height + 5.0).min((1.0 - y0) * height);
            let pixels = [
                x0 * raster.w as f64,
                y0 * raster.h as f64,
                x1 * raster.w as f64,
                y1 * raster.h as f64,
            ];
            if x1 <= x0 || y1 <= y0 || w < 2.0 || h < 2.0 || raster.coloured(pixels) {
                continue;
            }
            doc.push_str(&frame(&line.text, x0 * width, y0 * height, w, h));
            boxes.push(pixels);
            written += 1
        }
        for bbox in boxes {
            raster.erase(bbox)
        }
        file(
            &mut zip,
            &format!("word/media/page{i}.png"),
            &raster.encode()?,
        )?;
        write!(
            &mut rels,
            r#"<Relationship Id="img{i}" Type="{REL}/image" Target="media/page{i}.png"/>"#
        )?;
        let sect = section(width, height);
        if i < count {
            write!(&mut doc, "<w:p><w:pPr>{sect}</w:pPr></w:p>")?
        } else {
            doc.push_str(&sect)
        }
    }
    if written == 0 {
        return Err(invalid("文件沒有可定位的可編輯文字區塊。"));
    }
    doc.push_str("</w:body></w:document>");
    rels.push_str("</Relationships>");
    file(&mut zip, "word/document.xml", doc.as_bytes())?;
    file(&mut zip, "word/_rels/document.xml.rels", rels.as_bytes())?;
    Ok(zip.finish()?.into_inner())
}
