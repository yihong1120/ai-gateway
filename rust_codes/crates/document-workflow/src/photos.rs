//! Render admitted, naturally ordered phone photos as one 150 dpi PDF.
use crate::{Result, invalid};
use image::{
    DynamicImage, ImageDecoder, ImageFormat, Limits, RgbImage, RgbaImage,
    codecs::{
        jpeg::{JpegDecoder, JpegEncoder},
        png::PngDecoder,
        webp::WebPDecoder,
    },
    metadata::Orientation,
};
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref};
use serde::Deserialize;
use std::{
    fs::File,
    io::{Cursor, Read, Write},
    path::PathBuf,
};

const UNSUPPORTED: &str = "圖片格式不支援；請使用 JPG、PNG、WebP、HEIC 或 HEIF";
const ANIMATION: &str = "不支援動畫圖片；請上傳單張公文照片";
const INVALID: &str = "有圖片無法辨識；請上傳原始 JPG、PNG、WebP、HEIC 或 HEIF 照片";

#[derive(Deserialize)]
pub struct PhotoBatch {
    pub paths: Vec<PathBuf>,
    pub destination: PathBuf,
    pub max_bytes: u64,
    pub max_file_pixels: u64,
    pub max_total_pixels: u64,
    pub max_pages: usize,
    pub max_pdf_mb: Option<u64>,
}

#[derive(Eq, PartialEq, Ord, PartialOrd)]
enum FilenamePart<'a> {
    Number(usize, &'a str),
    Text(&'a str),
}
fn natural_key(name: &str) -> Vec<FilenamePart<'_>> {
    let mut key = Vec::new();
    let mut rest = name;
    while let Some(first) = rest.chars().next() {
        let numeric = first.is_ascii_digit();
        let end = rest
            .find(|c: char| c.is_ascii_digit() != numeric)
            .unwrap_or(rest.len());
        let (part, next) = rest.split_at(end);
        if numeric {
            let value = part.trim_start_matches('0');
            key.push(FilenamePart::Number(value.len(), value));
        } else {
            key.push(FilenamePart::Text(part));
        }
        rest = next;
    }
    key
}
/// Names use the host's Unicode NFKC/casefold and decimal tables.
pub fn natural_order(names: &[String]) -> Vec<usize> {
    let mut order: Vec<_> = (0..names.len()).collect();
    order.sort_by_cached_key(|&i| natural_key(&names[i]));
    order
}

pub struct DecodedHeif {
    pub width: u32,
    pub height: u32,
    pub orientation: u8,
    pub rgba: Vec<u8>,
}
fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i != 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
fn pixels(w: u32, h: u32, used: u64, batch: &PhotoBatch) -> Result<u64> {
    let count = u64::from(w) * u64::from(h);
    if count == 0 || count > batch.max_file_pixels {
        return Err(invalid(&format!(
            "單張圖片超過 {} 像素的安全處理上限",
            grouped(batch.max_file_pixels)
        )));
    }
    if count > batch.max_total_pixels.saturating_sub(used) {
        return Err(invalid(&format!(
            "圖片合計超過 {} 像素的安全處理上限",
            grouped(batch.max_total_pixels)
        )));
    }
    Ok(count)
}

fn decode(
    data: &[u8],
    used: u64,
    batch: &PhotoBatch,
    heif: &impl Fn(&[u8], u64, u64, u64) -> Result<DecodedHeif>,
) -> Result<(DynamicImage, u64)> {
    let input = Cursor::new(data);
    let mut limits = Limits::default();
    let max_alloc = batch
        .max_file_pixels
        .saturating_mul(8)
        .saturating_add(16 * 1024 * 1024);
    limits.max_alloc = Some(max_alloc);
    let mut decoder: Box<dyn ImageDecoder + '_> = match image::guess_format(data) {
        Ok(ImageFormat::Jpeg) => {
            // MPO is a multi-picture JPEG container. Check only APP2 segments
            // preceding the compressed scan, as Pillow does.
            if is_mpo(data) {
                return Err(invalid(UNSUPPORTED));
            }
            Box::new(JpegDecoder::new(input).map_err(|_| invalid(INVALID))?)
        }
        Ok(ImageFormat::Png) => {
            let d = PngDecoder::with_limits(input, limits.clone()).map_err(|_| invalid(INVALID))?;
            if d.is_apng().map_err(|_| invalid(INVALID))? && multi_png(data) {
                return Err(invalid(ANIMATION));
            }
            Box::new(d)
        }
        Ok(ImageFormat::WebP) => {
            let d = WebPDecoder::new(input).map_err(|_| invalid(INVALID))?;
            if d.has_animation() && !single_webp_frame(data) {
                return Err(invalid(ANIMATION));
            }
            Box::new(d)
        }
        _ if data.get(4..8) == Some(b"ftyp") => {
            let frame = heif(data, batch.max_file_pixels, batch.max_total_pixels, used)?;
            let count = pixels(frame.width, frame.height, used, batch)?;
            let img = RgbaImage::from_raw(frame.width, frame.height, frame.rgba)
                .ok_or_else(|| invalid(INVALID))?;
            let mut img = DynamicImage::ImageRgba8(img);
            img.apply_orientation(
                Orientation::from_exif(frame.orientation).unwrap_or(Orientation::NoTransforms),
            );
            return Ok((img, count));
        }
        Ok(_) => return Err(invalid(UNSUPPORTED)),
        Err(_) => return Err(invalid(INVALID)),
    };
    let (width, height) = decoder.dimensions();
    let count = pixels(width, height, used, batch)?;
    decoder.set_limits(limits).map_err(|_| invalid(INVALID))?;
    let orientation = decoder.orientation().map_err(|_| invalid(INVALID))?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| invalid(INVALID))?;
    image.apply_orientation(orientation);
    Ok((image, count))
}

fn is_mpo(data: &[u8]) -> bool {
    let mut b = data.get(2..).unwrap_or_default();
    while b.first() == Some(&255) {
        b = &b[1..];
        if b.first() == Some(&255) {
            continue;
        }
        let Some((&marker, rest)) = b.split_first() else {
            break;
        };
        if matches!(marker, 0xd9 | 0xda) {
            break;
        }
        if matches!(marker, 0x01 | 0xd0..=0xd8) {
            b = rest;
            continue;
        }
        let Some(len) = rest.get(..2) else { break };
        let n = u16::from_be_bytes([len[0], len[1]]) as usize;
        let Some(payload) = rest.get(2..n) else { break };
        if marker == 0xe2 && payload.starts_with(b"MPF\0") {
            return true;
        }
        b = &rest[n..];
    }
    false
}
fn multi_png(data: &[u8]) -> bool {
    let mut rest = data.get(8..).unwrap_or_default();
    let mut first_frame = false;
    while rest.len() >= 12 {
        let n = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        let Some((chunk, tail)) = rest[8..].split_at_checked(n) else {
            break;
        };
        match &rest[4..8] {
            b"acTL"
                if chunk.len() >= 4 && u32::from_be_bytes(chunk[..4].try_into().unwrap()) > 1 =>
            {
                return true;
            }
            b"fcTL" => first_frame = true,
            b"IDAT" => return !first_frame,
            _ => {}
        }
        let Some(next) = tail.get(4..) else {
            break;
        };
        rest = next;
    }
    false
}

// A WebP with an animation container and exactly one ANMF is a single image
// for WebUI. The selected decoder verifies the frame and renders it at canvas size.
fn single_webp_frame(data: &[u8]) -> bool {
    let mut chunks = data.get(12..).unwrap_or_default();
    let mut frames = 0;
    while chunks.len() >= 8 {
        let n = u32::from_le_bytes(chunks[4..8].try_into().unwrap()) as usize;
        let Some(next) = chunks[8..].get(n..).and_then(|tail| tail.get(n % 2..)) else {
            return false;
        };
        if &chunks[..4] == b"ANMF" {
            frames += 1;
            if frames > 1 {
                return false;
            }
        }
        chunks = next;
    }
    frames == 1
}

fn white_rgb(image: DynamicImage) -> RgbImage {
    if let DynamicImage::ImageLuma16(raw) = image {
        // The WebUI photo contract uses Pillow convert("RGB") on I;16 PNGs:
        // values above 255 saturate instead of rescaling the whole 16-bit range.
        return RgbImage::from_fn(raw.width(), raw.height(), |x, y| {
            image::Rgb([raw.get_pixel(x, y).0[0].min(255) as u8; 3])
        });
    }
    if !image.color().has_alpha() {
        return image.into_rgb8();
    }
    let rgba = image.into_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let over_white =
            |v| ((u32::from(v) * u32::from(a) + 255 * (255 - u32::from(a)) + 127) / 255) as u8;
        image::Rgb([over_white(r), over_white(g), over_white(b)])
    })
}

/// Normalise a single owned PNG or JPEG for a bounded vision request.
pub fn vision_png(data: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    if !matches!(
        image::guess_format(data),
        Ok(ImageFormat::Png | ImageFormat::Jpeg)
    ) || data.len() > 32 * 1024 * 1024
    {
        return Err(invalid(INVALID));
    }
    let limits = PhotoBatch {
        paths: Vec::new(),
        destination: PathBuf::new(),
        max_bytes: 32 * 1024 * 1024,
        max_file_pixels: 20_000_000,
        max_total_pixels: 20_000_000,
        max_pages: 1,
        max_pdf_mb: None,
    };
    let (picture, _) = decode(data, 0, &limits, &|_, _, _, _| Err(invalid(INVALID)))?;
    let (w, h) = (picture.width(), picture.height());
    let rgb = DynamicImage::ImageRgb8(white_rgb(picture));
    let image = if w.max(h) > 1600 {
        rgb.thumbnail(1600, 1600)
    } else {
        rgb
    };
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png)?;
    Ok((png.into_inner(), w, h))
}

pub fn render(
    batch: &PhotoBatch,
    heif: impl Fn(&[u8], u64, u64, u64) -> Result<DecodedHeif>,
) -> Result<()> {
    if batch.paths.is_empty() {
        return Err(invalid("沒有可處理的圖片"));
    }
    if batch.paths.len() > batch.max_pages || batch.paths.len() > 30 {
        return Err(invalid(&format!(
            "一次最多處理 {} 張圖片；請分批上傳同一份公文",
            batch.max_pages
        )));
    }
    let mut pdf = Pdf::new();
    let catalog = Ref::new(1);
    let tree = Ref::new(2);
    let mut seq = Ref::new(3);
    pdf.catalog(catalog).pages(tree);
    let mut page_ids = Vec::new();
    let mut bytes = 0;
    let mut used = 0;
    for path in &batch.paths {
        let file = File::open(path)?;
        let before = file.metadata()?;
        let remaining = batch.max_bytes.saturating_sub(bytes);
        let over_bytes = || {
            invalid(&format!(
                "圖片合計超過 {} MB 的安全處理上限",
                batch.max_bytes / (1024 * 1024)
            ))
        };
        if !before.is_file() {
            return Err(invalid(INVALID));
        }
        if before.len() > remaining {
            return Err(over_bytes());
        }
        let mut data = Vec::with_capacity(before.len() as usize);
        (&file)
            .take(remaining.saturating_add(1))
            .read_to_end(&mut data)?;
        if data.len() as u64 > remaining {
            return Err(over_bytes());
        }
        if data.len() as u64 != before.len() || file.metadata()?.modified()? != before.modified()? {
            return Err(invalid("本次附件已變更，未開始處理。"));
        }
        bytes += data.len() as u64;
        let (image, count) = decode(&data, used, batch, &heif)?;
        used += count;
        drop(data);
        let rgb = white_rgb(image);
        let (w, h) = rgb.dimensions();
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 75)
            .encode(rgb.as_raw(), w, h, image::ExtendedColorType::Rgb8)
            .map_err(|_| invalid(INVALID))?;
        let (page, image, stream) = (seq.bump(), seq.bump(), seq.bump());
        page_ids.push(page);
        let (wp, hp) = (w as f32 * 72.0 / 150.0, h as f32 * 72.0 / 150.0);
        let image_name = Name(b"Photo");
        let mut sheet = pdf.page(page);
        sheet
            .parent(tree)
            .media_box(Rect::new(0., 0., wp, hp))
            .contents(stream)
            .resources()
            .x_objects()
            .pair(image_name, image);
        sheet.finish();
        let mut photo = pdf.image_xobject(image, &jpeg);
        photo.filter(Filter::DctDecode);
        photo
            .width(w as i32)
            .height(h as i32)
            .color_space()
            .device_rgb();
        photo.bits_per_component(8);
        photo.finish();
        let mut content = Content::new();
        content
            .save_state()
            .transform([wp, 0., 0., hp, 0., 0.])
            .x_object(image_name)
            .restore_state();
        pdf.stream(stream, &content.finish());
    }
    pdf.pages(tree).count(page_ids.len() as i32).kids(page_ids);
    let data = pdf.finish();
    if let Some(mb) = batch.max_pdf_mb
        && data.len() as u64 > mb.saturating_mul(1024 * 1024)
    {
        return Err(invalid(&format!("PDF 超過 {mb} MB 的安全處理上限")));
    }
    // A cancelled/failed batch has no partially written PDF and this path can
    // never overwrite a source file, even when the caller provides the same path.
    let parent = batch.destination.parent().ok_or_else(|| invalid(INVALID))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&data)?;
    temp.persist_noclobber(&batch.destination)?;
    Ok(())
}
