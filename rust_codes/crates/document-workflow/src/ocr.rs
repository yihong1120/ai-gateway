//! Build a complete, page-tagged source for the cloud document reader from a
//! local native, scanned, or mixed PDF. Poppler supplies the native PDF tools.
use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use reqwest::Url;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{fs, process::Command, time::timeout};

use crate::{Result, invalid};

#[derive(Clone, Debug, clap::Args, serde::Deserialize)]
pub struct ReadSettings {
    #[arg(long, default_value = "http://127.0.0.1:8113")]
    pub paddle_url: String,
    #[arg(long, default_value_t = 30)]
    pub max_pdf_size_mb: usize,
    #[arg(long, default_value_t = 60)]
    pub max_pdf_pages: usize,
    #[arg(long, default_value_t = 3)]
    pub ocr_chunk_pages: usize,
    #[arg(long, default_value_t = 10)]
    pub max_ocr_pages: usize,
    #[arg(long, default_value_t = 4096)]
    pub max_new_tokens: u16,
    #[arg(long, default_value_t = 120)]
    pub timeout_seconds: u64,
    #[arg(long, default_value_t = 80000)]
    pub max_source_chars: usize,
    #[arg(long = "eip-large-sources")]
    pub large_sources: bool,
}

impl Default for ReadSettings {
    fn default() -> Self {
        Self {
            paddle_url: "http://127.0.0.1:8113".into(),
            max_pdf_size_mb: 30,
            max_pdf_pages: 60,
            ocr_chunk_pages: 3,
            max_ocr_pages: 10,
            max_new_tokens: 4096,
            timeout_seconds: 120,
            max_source_chars: 80_000,
            large_sources: false,
        }
    }
}

impl ReadSettings {
    pub(crate) fn validate(&self) -> Result<()> {
        if !(1..=100).contains(&self.max_pdf_size_mb)
            || !(1..=100).contains(&self.max_pdf_pages)
            || !(1..=10).contains(&self.ocr_chunk_pages)
            || !(1..=30).contains(&self.max_ocr_pages)
            || !(256..=8192).contains(&self.max_new_tokens)
            || !(15..=900).contains(&self.timeout_seconds)
            || !(2000..=200000).contains(&self.max_source_chars)
        {
            return Err(invalid("公文辨識設定超出允許範圍。"));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct SemanticSource {
    pub kind: &'static str,
    pub text: String,
    pub structural_lines: Vec<usize>,
}

struct PageText {
    lines: Vec<String>,
    structural_lines: Vec<usize>,
    next_line: usize,
}

impl PageText {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            structural_lines: Vec::new(),
            next_line: 1,
        }
    }

    fn append(&mut self, text: &str, marker: bool) {
        if marker {
            self.structural_lines.push(self.next_line);
        }
        let text = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\x0c', "\n\n<page-break />\n\n");
        // Count Unicode line boundaries as Python splitlines() does.
        self.next_line += text
            .chars()
            .filter(|c| {
                matches!(
                    c,
                    '\n' | '\x0b'
                        | '\u{1c}'
                        | '\u{1d}'
                        | '\u{1e}'
                        | '\u{85}'
                        | '\u{2028}'
                        | '\u{2029}'
                )
            })
            .count()
            + 1;
        self.lines.push(text);
    }

    fn page(&mut self, index: usize) {
        if !self.lines.is_empty() {
            self.append("", false);
        }
        self.append(&format!("<page index=\"{index}\">"), true);
    }

    fn finish(self, kind: &'static str, max_chars: Option<usize>) -> Result<SemanticSource> {
        let text = self.lines.join("\n");
        if text.chars().any(|c| c < ' ' && c != '\t' && c != '\n') {
            return Err(invalid("無法取得完整文字供雲端公文判讀"));
        }
        if max_chars.is_some_and(|limit| text.chars().count() > limit) {
            return Err(invalid("公文文字超過完整雲端判讀上限；請分拆文件後再試"));
        }
        Ok(SemanticSource {
            kind,
            text,
            structural_lines: self.structural_lines,
        })
    }
}

fn native_pages(text: &str) -> Vec<&str> {
    let mut pages: Vec<_> = text.split('\x0c').map(str::trim).collect();
    if text.trim_end_matches(['\r', '\n']).ends_with('\x0c') {
        pages.pop();
    }
    pages
}

pub fn native_source(text: &str, max_chars: Option<usize>) -> Result<SemanticSource> {
    let mut tagged = PageText::new();
    for (i, page) in native_pages(text).iter().enumerate() {
        tagged.page(i + 1);
        tagged.append(page, false);
        tagged.append("</page>", true);
    }
    tagged.finish("native_pdf_text", max_chars)
}

fn number(v: &Value) -> Option<f64> {
    let f = v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())?;
    (f.is_finite() && f >= 0.0).then_some(f)
}

fn bbox(block: &Value) -> bool {
    if let Some(polygon) = block["block_polygon_points"].as_array() {
        let mut bounds = (f64::INFINITY, f64::INFINITY, 0.0_f64, 0.0_f64);
        let valid = polygon.len() >= 3
            && polygon.iter().all(|point| {
                let (Some(x), Some(y)) = (number(&point[0]), number(&point[1])) else {
                    return false;
                };
                bounds = (
                    bounds.0.min(x),
                    bounds.1.min(y),
                    bounds.2.max(x),
                    bounds.3.max(y),
                );
                true
            });
        if valid {
            return bounds.2 > bounds.0 && bounds.3 > bounds.1;
        }
    }
    let Some(bounds) = block["block_bbox"].as_array().filter(|p| p.len() >= 4) else {
        return false;
    };
    match (
        number(&bounds[0]),
        number(&bounds[1]),
        number(&bounds[2]),
        number(&bounds[3]),
    ) {
        (Some(x0), Some(y0), Some(x1), Some(y1)) => x1 > x0 && y1 > y0,
        _ => false,
    }
}

pub(crate) fn reflow(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut result = String::new();
    let mut paragraph = false;
    for line in text.split('\n').map(str::trim) {
        if line.is_empty() {
            paragraph = !result.is_empty();
            continue;
        }
        if paragraph {
            result.push_str("\n\n");
        } else if result
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
            && line.as_bytes()[0].is_ascii_alphanumeric()
        {
            result.push(' ');
        }
        result.push_str(line);
        paragraph = false;
    }
    result
}

fn append_layout(
    text: &mut PageText,
    response: &Value,
    first: usize,
    count: usize,
) -> Result<bool> {
    if response["errorCode"].as_f64() != Some(0.0) {
        return Err(invalid(
            "GPU OCR 無法處理此文件；請確認 PDF 未加密且掃描完整",
        ));
    }
    let result = &response["result"];
    let items = result["layoutParsingResults"]
        .as_array()
        .filter(|a| a.len() == count)
        .ok_or_else(|| invalid("GPU OCR 回傳頁數不符，未使用不完整結果"))?;
    if !result["dataInfo"].is_null()
        && (!result["dataInfo"].is_object()
            || result["dataInfo"]
                .get("pages")
                .is_some_and(|v| !v.is_array()))
    {
        return Err(invalid("GPU OCR 回傳頁面資訊不符"));
    }
    let mut recognized = false;
    for (index, page) in items.iter().enumerate() {
        let pruned = &page["prunedResult"];
        if !pruned.is_object() {
            return Err(invalid("GPU OCR 回傳的頁面缺少版面資訊"));
        }
        if !pruned["page_index"].is_null() && pruned["page_index"].as_u64() != Some(index as u64) {
            return Err(invalid("GPU OCR 回傳頁序不符，未使用錯置結果"));
        }
        for dimension in ["width", "height"] {
            let positive = |v: &Value| number(v).is_some_and(|n| n > 0.0);
            if !positive(&pruned[dimension])
                && !positive(&result["dataInfo"]["pages"][index][dimension])
            {
                return Err(invalid("GPU OCR 回傳的頁面缺少尺寸"));
            }
        }
        text.page(first + index);
        let mut in_page = false;
        if let Some(items) = pruned["parsing_res_list"].as_array() {
            for block in items {
                let Some(content) = block["block_content"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                if !bbox(block) {
                    continue;
                }
                if in_page {
                    text.append("", false);
                }
                text.append("<ocr-block>", true);
                text.append(&reflow(content), false);
                text.append("</ocr-block>", true);
                in_page = true;
                recognized = true;
            }
        }
        text.append("</page>", true);
    }
    Ok(recognized)
}

pub fn layout_source(
    response: &Value,
    expected_pages: usize,
    max_chars: Option<usize>,
) -> Result<SemanticSource> {
    let mut text = PageText::new();
    if !append_layout(&mut text, response, 1, expected_pages)? {
        return Err(invalid("GPU OCR 沒有辨識到可用的版面文字"));
    }
    text.finish("paddle_layout_ocr", max_chars)
}

pub(crate) async fn poppler(tool: &str, args: &[&OsStr], seconds: u64) -> Result<Vec<u8>> {
    let output = timeout(
        Duration::from_secs(seconds),
        Command::new(tool)
            .args(args)
            .kill_on_drop(true)
            .env("LC_ALL", "C")
            .output(),
    )
    .await
    .map_err(|_| invalid("文件辨識逾時，請改用較小或較清楚的 PDF"))??;
    if !output.status.success() {
        return Err(invalid("文件文字擷取失敗，請確認 PDF 沒有損毀或加密"));
    }
    Ok(output.stdout)
}

pub(crate) fn paddle_endpoint(configured: &str) -> Result<Url> {
    let value = configured.trim().trim_end_matches('/');
    let port = value
        .strip_prefix("http://127.0.0.1:")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|p| *p > 0)
        .ok_or_else(|| invalid("GPU OCR 服務必須設定為本機 loopback 位址；請聯絡管理員"))?;
    Ok(Url::parse(&format!(
        "http://127.0.0.1:{port}/layout-parsing"
    ))?)
}

pub(crate) async fn read_chunk(
    path: &Path,
    settings: &ReadSettings,
    client: &reqwest::Client,
    url: &Url,
    spotting: bool,
) -> Result<Value> {
    let bytes = fs::read(path).await?;
    let mut body = json!({"file":STANDARD.encode(bytes),"fileType":0,"useLayoutDetection":!spotting,
        "restructurePages":false,"visualize":false,"maxNewTokens":settings.max_new_tokens});
    if spotting {
        body["promptLabel"] = json!("spotting");
    }
    let _request = crate::activity::ocr();
    let response = client
        .post(url.clone())
        .json(&body)
        .send()
        .await
        .map_err(|_| invalid("目前無法連線至本機 GPU OCR 服務；請聯絡管理員"))?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(invalid("GPU OCR 服務暫時無法處理此文件；請稍後再試"));
    }
    Ok(response.json().await?)
}

pub(crate) async fn chunk_file(
    pdf: &Path,
    dir: &Path,
    first: usize,
    last: usize,
) -> Result<std::path::PathBuf> {
    let pattern = dir.join("page-%d.pdf");
    poppler(
        "pdfseparate",
        &[
            "-f".as_ref(),
            first.to_string().as_ref(),
            "-l".as_ref(),
            last.to_string().as_ref(),
            pdf.as_os_str(),
            pattern.as_os_str(),
        ],
        30,
    )
    .await?;
    let mut pages: Vec<_> = (first..=last)
        .map(|n| dir.join(format!("page-{n}.pdf")))
        .collect();
    if pages.len() == 1 {
        return Ok(pages.pop().unwrap());
    }
    let combined = dir.join("chunk.pdf");
    pages.push(combined.clone());
    let arguments: Vec<_> = pages.iter().map(|p| p.as_os_str()).collect();
    poppler("pdfunite", &arguments, 30).await?;
    Ok(combined)
}

pub(crate) async fn pdf_page_count(path: &Path) -> Result<Option<usize>> {
    let pdfinfo = poppler("pdfinfo", &[path.as_os_str()], 15).await?;
    Ok(String::from_utf8_lossy(&pdfinfo)
        .lines()
        .find_map(|s| s.strip_prefix("Pages:")?.trim().parse::<usize>().ok()))
}

pub async fn read_document(path: &Path, settings: &ReadSettings) -> Result<SemanticSource> {
    settings.validate()?;
    let pdf = fs::canonicalize(path).await?;
    let meta = fs::metadata(&pdf).await?;
    if !meta.is_file()
        || (!settings.large_sources && meta.len() > settings.max_pdf_size_mb as u64 * 1024 * 1024)
    {
        return Err(invalid("文件大小超過處理上限或檔案無效。"));
    }
    let pages = pdf_page_count(&pdf)
        .await?
        .filter(|n| *n > 0 && (settings.large_sources || *n <= settings.max_pdf_pages))
        .ok_or_else(|| invalid("無法確認 PDF 頁數或已超過處理上限"))?;
    let raw = poppler(
        "pdftotext",
        &["-raw".as_ref(), pdf.as_os_str(), "-".as_ref()],
        30,
    )
    .await?;
    let native = String::from_utf8_lossy(&raw);
    let images = poppler("pdfimages", &["-list".as_ref(), pdf.as_os_str()], 30).await?;
    // pdfimages reports images as actually drawn, including inline images and masks.
    let raster = String::from_utf8_lossy(&images).lines().any(|line| {
        line.split_whitespace()
            .next()
            .is_some_and(|n| n.parse::<usize>().is_ok())
    });
    let extracted = native_pages(&native);
    let max_chars = (!settings.large_sources).then_some(settings.max_source_chars);
    if !raster && extracted.len() == pages && extracted.iter().all(|page| !page.is_empty()) {
        return native_source(&native, max_chars);
    }
    let url = paddle_endpoint(&settings.paddle_url)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(settings.timeout_seconds))
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    let stride = settings.ocr_chunk_pages.min(settings.max_ocr_pages);
    let mut text = PageText::new();
    let mut recognized = false;
    for first in (1..=pages).step_by(stride) {
        let last = (first + stride - 1).min(pages);
        let response = if pages <= stride {
            read_chunk(&pdf, settings, &client, &url, false).await?
        } else {
            let dir = tempfile::tempdir()?;
            let chunk = chunk_file(&pdf, dir.path(), first, last).await?;
            read_chunk(&chunk, settings, &client, &url, false).await?
        };
        recognized |= append_layout(&mut text, &response, first, last - first + 1)?;
    }
    if !recognized {
        return Err(invalid("GPU OCR 沒有辨識到可用的版面文字"));
    }
    text.finish("paddle_layout_ocr", max_chars)
}
