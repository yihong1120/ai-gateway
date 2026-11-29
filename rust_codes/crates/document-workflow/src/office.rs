//! Normalize supported Office attachments using the workflow's isolated converter.
use crate::{Result, invalid};
use std::{
    fs::File,
    io::{Read, Seek},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tempfile::TempDir;
use tokio::{fs, process::Command, time::timeout};
use uuid::Uuid;
use zip::ZipArchive;

const INVALID: &str = "附件內容與 PDF／Word／ODT 格式不符、已加密或包含不支援的巨集，已停止處理。";
const SETTINGS: &str = r#"<?xml version="1.0"?>
<oor:items xmlns:oor="http://openoffice.org/2001/registry">
<item oor:path="/org.openoffice.Office.Common/Security/Scripting">
<prop oor:name="DisableMacrosExecution" oor:op="fuse"><value>true</value></prop>
<prop oor:name="DisableActiveContent" oor:op="fuse"><value>true</value></prop>
<prop oor:name="MacroSecurityLevel" oor:op="fuse"><value>3</value></prop>
</item></oor:items>"#;

pub fn validate(path: &Path) -> Result<String> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut file = File::open(path)?;
    let mut prefix = Vec::new();
    (&mut file).take(16).read_to_end(&mut prefix)?;
    let ok = match ext.as_str() {
        "pdf" => prefix.starts_with(b"%PDF-"),
        "doc" => {
            prefix.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1") || prefix.starts_with(b"{\\rtf")
        }
        "odt" | "docx" => {
            file.rewind()?;
            let mut archive = ZipArchive::new(file)?;
            for index in 0..archive.len() {
                let entry = archive.by_index_raw(index)?;
                let name = entry.name()?.to_lowercase();
                if entry.encrypted()
                    || name.ends_with("vbaproject.bin")
                    || (ext == "odt"
                        && (name.starts_with("basic/") || name.starts_with("scripts/")))
                {
                    return Err(invalid(INVALID));
                }
            }
            if ext == "docx" {
                ["[Content_Types].xml", "word/document.xml"]
                    .iter()
                    .all(|name| archive.index_for_name(name).is_some())
            } else if ["mimetype", "content.xml", "META-INF/manifest.xml"]
                .iter()
                .all(|name| archive.index_for_name(name).is_some())
            {
                let entry = archive.by_name("mimetype")?;
                let mut data = Vec::new();
                if entry.size() >= 100 {
                    return Err(invalid(INVALID));
                }
                entry.take(100).read_to_end(&mut data)?;
                data == b"application/vnd.oasis.opendocument.text"
            } else {
                false
            }
        }
        _ => false,
    };
    if !ok {
        return Err(invalid(INVALID));
    }
    Ok(ext)
}

pub struct NormalizedPdf {
    pub path: PathBuf,
    _scratch: Option<TempDir>,
}

/// File stores can keep an admitted PDF at an opaque key without its display
/// name. Other formats still require the matching suffix and archive checks.
pub async fn normalize_for_read(path: &Path, limit: Option<u64>) -> Result<NormalizedPdf> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(ext.as_str(), "pdf" | "doc" | "odt" | "docx") {
        return normalize(path, limit).await;
    }
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let file = File::open(&path)?;
        let meta = file.metadata()?;
        let mut prefix = Vec::new();
        if !meta.is_file()
            || limit.is_some_and(|n| meta.len() > n)
            || file.take(5).read_to_end(&mut prefix)? != 5
            || prefix != b"%PDF-"
        {
            return Err(invalid(INVALID));
        }
        Ok(NormalizedPdf {
            path,
            _scratch: None,
        })
    })
    .await?
}

struct RunningContainer {
    name: Option<String>,
    child: Option<tokio::process::Child>,
}
impl Drop for RunningContainer {
    fn drop(&mut self) {
        if let Some(name) = self.name.take() {
            if let Some(mut child) = self.child.take() {
                let _ = child.start_kill();
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    runtime.spawn(async move {
                        let _ = child.wait().await;
                    });
                }
            }
            // The drop path also covers cancellation while waiting for LibreOffice.
            let _ = std::thread::Builder::new()
                .name("office-cleanup".into())
                .spawn(move || {
                    let _ = std::process::Command::new("docker")
                        .args(["rm", "-f", &name])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                });
        }
    }
}

pub async fn normalize(path: &Path, limit: Option<u64>) -> Result<NormalizedPdf> {
    let source = fs::canonicalize(path).await?;
    let meta = fs::metadata(&source).await?;
    if !meta.is_file() || limit.is_some_and(|n| meta.len() > n) {
        return Err(invalid("附件檔案無效或超過大小上限。"));
    }
    let input = source.clone();
    let ext = tokio::task::spawn_blocking(move || validate(&input)).await??;
    if ext == "pdf" {
        return Ok(NormalizedPdf {
            path: source,
            _scratch: None,
        });
    }
    let scratch = tempfile::Builder::new().prefix("eip-office-").tempdir()?;
    let dir = scratch.path();
    let attachment = format!("source.{ext}");
    let copied = dir.join(&attachment);
    fs::copy(&source, &copied).await?;
    // Use the same bytes for validation as the container, even if the source changed.
    tokio::task::spawn_blocking(move || validate(&copied)).await??;
    let profile = dir.join("profile/user");
    fs::create_dir_all(&profile).await?;
    fs::write(profile.join("registrymodifications.xcu"), SETTINGS).await?;
    let host = fs::metadata(dir).await?;
    let name = format!("eip-office-{}", Uuid::new_v4().simple());
    let mut cleanup = RunningContainer {
        name: Some(name.clone()),
        child: None,
    };
    let process = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--pull=never",
            "--name",
            &name,
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--memory=1g",
            "--cpus=2",
            "--pids-limit=128",
            "--user",
            &format!("{}:{}", host.uid(), host.gid()),
            "--tmpfs",
            "/tmp:rw,noexec,nosuid,size=128m",
            "--mount",
            &format!("type=bind,src={},dst=/work", dir.display()),
            "ai-gateway/eip-office:1",
            "--convert-to",
            "pdf:writer_pdf_Export",
            "--outdir",
            "/work",
            &format!("/work/{attachment}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let process = cleanup.child.insert(process);
    let status = timeout(Duration::from_secs(120), process.wait()).await??;
    if !status.success() {
        return Err(invalid(
            "Word／ODT 轉 PDF 失敗，請確認檔案未加密及隔離轉換服務可用。",
        ));
    }
    cleanup.name = None;
    let output = dir.join("source.pdf");
    let meta = fs::symlink_metadata(&output).await?;
    if !meta.file_type().is_file() || limit.is_some_and(|n| meta.len() > n) {
        return Err(invalid(INVALID));
    }
    validate(&output)?;
    Ok(NormalizedPdf {
        path: output,
        _scratch: Some(scratch),
    })
}
