//! Bounded PDF text and single-page OCR. The decoder process sees only its input and system libraries.
use super::Error;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    io::{Read, Seek, SeekFrom},
    path::Path,
    process::Stdio,
    sync::LazyLock,
    time::Duration,
};
use tokio::{process::Command, sync::Semaphore, time::timeout};

const PDF: Error = Error::Denied(
    "invalid_document",
    "PDF 無法完整解讀、已加密或超出閱讀範圍。",
);
pub const NOTICE: &str =
    "PDF 文字層閱讀；空白頁可能是掃描影像，可明確使用 mode=ocr 指定 page。非圖面語意或版面驗證。";
static SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(3));

async fn run(file: &Path, tool: &str, args: &[&str], limit: u64) -> Result<Vec<u8>, Error> {
    run_isolated(Input::Path(file), None, tool, args, limit).await
}

enum Input<'a> {
    Path(&'a Path),
    Stream(std::fs::File),
}

async fn run_isolated(
    input: Input<'_>,
    request: Option<&Path>,
    tool: &str,
    args: &[&str],
    limit: u64,
) -> Result<Vec<u8>, Error> {
    let _permit = SLOTS.acquire().await.map_err(|_| Error::Unavailable)?;
    let mut out = tempfile::tempfile().map_err(|_| Error::Unavailable)?;
    let mut job = Command::new("prlimit");
    job.args(["--as=1500000000", "--cpu=20", "--nofile=128", "--core=0"])
        .arg(format!("--fsize={limit}"))
        .args([
            "--",
            "bwrap",
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
            "--setenv",
            "LC_ALL",
            "C",
            "--setenv",
            "HOME",
            "/tmp",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--symlink",
            "usr/bin",
            "/bin",
            "--ro-bind-try",
            "/etc/fonts",
            "/etc/fonts",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--dir",
            "/input",
        ]);
    let stdin = match input {
        Input::Path(file) => {
            job.arg("--ro-bind").arg(file).arg("/input/file.pdf");
            Stdio::null()
        }
        Input::Stream(file) => Stdio::from(file),
    };
    if let Some(request) = request {
        job.arg("--ro-bind").arg(request).arg("/input/request.json");
    }
    if args.first() == Some(&"calculate-report") {
        for dir in ["/etc/libreoffice", "/var/lib/libreoffice"] {
            job.arg("--ro-bind-try").arg(dir).arg(dir);
        }
    }
    if tool == "/reader" {
        #[cfg(not(any(test, feature = "test-fixtures")))]
        let executable = std::env::current_exe().map_err(|_| Error::Unavailable)?;
        #[cfg(any(test, feature = "test-fixtures"))]
        let executable = std::env::var_os("TEST_COMPANY_MCP_BINARY")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::current_exe().ok())
            .ok_or(Error::Unavailable)?;
        job.arg("--ro-bind").arg(executable).arg("/reader");
    }
    if tool == "/cad-reader" {
        let binary = std::env::current_exe()
            .map_err(|_| Error::Unavailable)?
            .with_file_name("cad-reader");
        job.arg("--ro-bind").arg(binary).arg("/cad-reader");
    }
    job.arg("--")
        .arg(OsStr::new(tool))
        .args(args)
        .kill_on_drop(true)
        .stdin(stdin)
        .stderr(Stdio::null())
        .stdout(Stdio::from(
            out.try_clone().map_err(|_| Error::Unavailable)?,
        ));
    let status = timeout(Duration::from_secs(30), job.status())
        .await
        .map_err(|_| PDF)?
        .map_err(|_| Error::Unavailable)?;
    if !status.success() || out.metadata().map_err(|_| PDF)?.len() > limit {
        return Err(PDF);
    }
    out.seek(SeekFrom::Start(0)).map_err(|_| PDF)?;
    let mut bytes = vec![];
    out.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| PDF)?;
    Ok(bytes)
}
/// Parse a private drawing in a separate process without network access or service credentials.
pub async fn inspect_cad(path: &Path, format: &str, args: &Value) -> Result<Value, Error> {
    if !matches!(format, "dxf" | "dwg") {
        return Err(Error::Denied("invalid_format", "請使用 DXF 或 DWG。"));
    }
    let selection=json!({"view":args["view"],"query":args["query"],"start":args["start"],"limit":args["limit"]}).to_string();
    let raw = run(
        path,
        "/cad-reader",
        &["/input/file.pdf", format, &selection],
        256_000,
    )
    .await?;
    serde_json::from_slice(&raw).map_err(|_| Error::Denied("invalid_drawing", "圖檔無法讀取。"))
}
/// Render a private DXF draft with the same memory, file and network isolation as inspection.
pub async fn render_cad(file: &Path, request: &Path, operation: &str) -> Result<Vec<u8>, Error> {
    if !matches!(operation, "create" | "edit") {
        return Err(Error::Denied("invalid_operation", "無效的 CAD 操作。"));
    }
    run_isolated(
        Input::Path(file),
        Some(request),
        "/cad-reader",
        &["/input/file.pdf", operation, "/input/request.json"],
        20_000_000,
    )
    .await
}
async fn info(file: &Path, page: usize) -> Result<(usize, f64, f64), Error> {
    let page = page.to_string();
    let raw = run(
        file,
        "/usr/bin/pdfinfo",
        &["-f", &page, "-l", &page, "/input/file.pdf"],
        1_000_000,
    )
    .await?;
    let s = std::str::from_utf8(&raw).map_err(|_| PDF)?;
    let field = |k: &str| s.lines().find_map(|l| l.strip_prefix(k).map(str::trim));
    let count = field("Pages:")
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| (1..=100).contains(n))
        .ok_or(PDF)?;
    if !field("Encrypted:").is_some_and(|v| v.starts_with("no")) {
        return Err(PDF);
    }
    let size = s
        .lines()
        .find_map(|l| {
            l.starts_with("Page")
                .then(|| l.split_once("size:").map(|(_, v)| v.trim()))
                .flatten()
        })
        .ok_or(PDF)?;
    let dims: Vec<_> = size.split_whitespace().collect();
    let num = |i: usize| {
        dims.get(i)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or(PDF)
    };
    Ok((count, num(0)?, num(2)?))
}
pub async fn blocks(file: &Path) -> Result<Vec<Value>, Error> {
    let (count, _, _) = info(file, 1).await?;
    let (text, images) = tokio::try_join!(
        run(
            file,
            "/usr/bin/pdftotext",
            &["-layout", "/input/file.pdf", "-"],
            30_000_000
        ),
        run(
            file,
            "/usr/bin/pdfimages",
            &["-list", "/input/file.pdf"],
            3_000_000
        )
    )?;
    let mut pages = std::str::from_utf8(&text)
        .map_err(|_| PDF)?
        .split('\x0c')
        .collect::<Vec<_>>();
    if pages.last().is_some_and(|s| s.trim().is_empty()) {
        pages.pop();
    }
    if pages.len() != count {
        return Err(PDF);
    }
    let list = std::str::from_utf8(&images).map_err(|_| PDF)?;
    let raster: std::collections::HashSet<usize> = list
        .lines()
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .collect();
    Ok(pages.into_iter().enumerate().map(|(i,text)|json!({"location":format!("page:{}",i+1),"text":text,"needs_ocr":text.trim().is_empty(),"has_images":raster.contains(&(i+1))})).collect())
}

/// Render only the selected page inside the same bounded document sandbox as OCR.
pub async fn vision_page(file: &Path, page: usize) -> Result<(Vec<u8>, usize), Error> {
    let (count, w, h) = info(file, page).await?;
    if page == 0 || page > count || !w.is_finite() || !h.is_finite() || w * h * 4.0 > 20_000_000.0 {
        return Err(PDF);
    }
    let n = page.to_string();
    let bytes = run(
        file,
        "/usr/bin/pdftoppm",
        &[
            "-scale-to",
            "1600",
            "-png",
            "-f",
            &n,
            "-l",
            &n,
            "-singlefile",
            "/input/file.pdf",
        ],
        8_000_000,
    )
    .await?;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(PDF);
    }
    Ok((bytes, count))
}
pub async fn ocr(file: &Path, page: usize) -> Result<Vec<Value>, Error> {
    let (count, w, h) = info(file, page).await?;
    if page == 0 || page > count || w * h * 4.0 > 20_000_000.0 {
        return Err(PDF);
    }
    let n = page.to_string();
    let png = run(
        file,
        "/usr/bin/pdftoppm",
        &[
            "-r",
            "144",
            "-png",
            "-f",
            &n,
            "-l",
            &n,
            "-singlefile",
            "/input/file.pdf",
        ],
        20_000_000,
    )
    .await?;
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(PDF);
    }
    ocr_png(&png, page).await
}
pub async fn ocr_png(png: &[u8], page: usize) -> Result<Vec<Value>, Error> {
    let configured =
        std::env::var("COMPANY_AGENT_OCR_URL").unwrap_or_else(|_| "http://127.0.0.1:8113".into());
    let base = reqwest::Url::parse(&configured).map_err(|_| Error::Unavailable)?;
    if base.scheme() != "http"
        || base.host_str() != Some("127.0.0.1")
        || base.port().is_none()
        || base.path() != "/"
        || base.username() != ""
        || base.password().is_some()
        || base.fragment().is_some()
        || base.query().is_some()
    {
        return Err(Error::Unavailable);
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| Error::Unavailable)?;
    let data = json!({"file":STANDARD.encode(png),"fileType":1,"useLayoutDetection":true,"restructurePages":false,"visualize":false,"maxNewTokens":4096});
    let mut r = client
        .post(
            base.join("/layout-parsing")
                .map_err(|_| Error::Unavailable)?,
        )
        .json(&data)
        .send()
        .await
        .map_err(|_| Error::Unavailable)?;
    if !r.status().is_success() {
        return Err(Error::Unavailable);
    }
    let mut bytes = vec![];
    while let Some(chunk) = r.chunk().await.map_err(|_| Error::Unavailable)? {
        if bytes.len() + chunk.len() > 8_000_000 {
            return Err(PDF);
        }
        bytes.extend_from_slice(&chunk)
    }
    let result: Value = serde_json::from_slice(&bytes).map_err(|_| PDF)?;
    if result["errorCode"] != 0 {
        return Err(PDF);
    }
    let pages = result["result"]["layoutParsingResults"]
        .as_array()
        .filter(|p| p.len() == 1)
        .ok_or(PDF)?;
    let parsed = pages[0]["prunedResult"]["parsing_res_list"]
        .as_array()
        .ok_or(PDF)?;
    let mut blocks = vec![];
    for (index, item) in parsed.iter().enumerate() {
        let v = item["block_content"]
            .as_str()
            .ok_or(PDF)?
            .chars()
            .collect::<Vec<_>>();
        for (part, text) in v.chunks(5000).enumerate() {
            blocks.push(json!({"location":format!("page:{page}/block:{index}/offset:{}",part*5000),"text":text.iter().collect::<String>(),"bbox":item["block_bbox"],"label":item["block_label"]}));
        }
    }
    if blocks.is_empty() || super::json_text(&json!(blocks)).chars().count() > 1_000_000 {
        return Err(PDF);
    }
    Ok(blocks)
}

pub async fn office(file: &Path, ext: &str, start: usize, limit: usize) -> Result<Value, Error> {
    let raw = run(
        file,
        "/reader",
        &[
            "inspect-office",
            "/input/file.pdf",
            ext,
            &start.to_string(),
            &limit.to_string(),
        ],
        180_000,
    )
    .await?;
    serde_json::from_slice(&raw).map_err(|_| PDF)
}

pub(super) async fn presentation(
    file: std::fs::File,
    start: u64,
    limit: u64,
) -> Result<Value, Error> {
    let raw = run_isolated(
        Input::Stream(file),
        None,
        "/reader",
        &[
            "inspect-office",
            "/dev/stdin",
            "pptx",
            &start.to_string(),
            &limit.to_string(),
        ],
        180_000,
    )
    .await
    .map_err(|_| {
        Error::Denied(
            "invalid_presentation",
            "簡報無法解析、已加密或超出可讀取範圍。",
        )
    })?;
    serde_json::from_slice(&raw).map_err(|_| Error::Unavailable)
}

pub async fn sheet(file: &Path, args: &Value) -> Result<Value, Error> {
    let raw = run(
        file,
        "/reader",
        &[
            "inspect-sheet",
            "/input/file.pdf",
            args["sheet"].as_str().unwrap_or_default(),
            &args["start_row"].as_u64().unwrap_or(1).to_string(),
            &args["row_limit"].as_u64().unwrap_or(20).to_string(),
            &args["column_limit"].as_u64().unwrap_or(20).to_string(),
        ],
        180_000,
    )
    .await?;
    serde_json::from_slice(&raw).map_err(|_| PDF)
}

pub async fn column_statistics(file: &Path, args: &Value) -> Result<Value, Error> {
    let raw = run(
        file,
        "/reader",
        &[
            "analyze-sheet",
            "/input/file.pdf",
            args["sheet"].as_str().unwrap_or(""),
            &args["column"].to_string(),
            &args["start_row"].as_u64().unwrap_or(1).to_string(),
            &args["end_row"].to_string(),
        ],
        80_000,
    )
    .await?;
    serde_json::from_slice(&raw)
        .map_err(|_| Error::Denied("invalid_spreadsheet", "無法分析指定欄位。"))
}

pub async fn edit_office_run(bytes: &[u8], ext: &str, args: &Value) -> Result<Vec<u8>, Error> {
    use std::io::Write;
    if !matches!(ext, "docx" | "pptx" | "xlsx") || bytes.len() > 20_000_000 {
        return Err(Error::Denied(
            "unsupported_document",
            "目前僅接受 DOCX 及 PPTX 文字修訂。",
        ));
    }
    let mut source = tempfile::NamedTempFile::new().map_err(|_| Error::Unavailable)?;
    source.write_all(bytes).map_err(|_| Error::Unavailable)?;
    let mut request = tempfile::NamedTempFile::new().map_err(|_| Error::Unavailable)?;
    serde_json::to_writer(&mut request, args).map_err(|_| Error::Unavailable)?;
    run_isolated(
        Input::Path(source.path()),
        Some(request.path()),
        "/reader",
        &[
            if ext == "xlsx" {
                "edit-workbook"
            } else {
                "edit-office-run"
            },
            "/input/file.pdf",
            ext,
            "/input/request.json",
        ],
        20_000_000,
    )
    .await
}

pub async fn calculate_report(args: &Value) -> Result<Vec<u8>, Error> {
    let file = tempfile::NamedTempFile::new().map_err(|_| Error::Unavailable)?;
    serde_json::to_writer(file.as_file(), args).map_err(|_| Error::Unavailable)?;
    run(
        file.path(),
        "/reader",
        &["calculate-report", "/input/file.pdf"],
        20_000_000,
    )
    .await
}
