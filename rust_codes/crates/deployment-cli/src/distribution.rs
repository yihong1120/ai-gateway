//! Reproducible public source archives used by the deployment tools.

use anyhow::{Context, Result, ensure};
use clap::Args;
use regex::Regex;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
use std::path::{Path, PathBuf};
use zip::{CompressionMethod, DateTime, ZipWriter, write::SimpleFileOptions};

const PACKAGE: &str = "examples/company_ai_access";
const PUBLIC_FILES: &str = include_str!("company_ai_release_files.txt");
const PORTALS: &[&str] = &[
    "https://ai-dev.changdar-server.mooo.com",
    "https://ai.changdar-server.mooo.com",
    "https://changdar-server.mooo.com",
];
const SETUP: &str = "examples/company_ai_access/windows/Setup-CompanyAI.ps1";
const DEFAULT_PORTAL: &[u8] = b"[string]$Portal = 'https://ai-dev.changdar-server.mooo.com'";
const RELEASE_README: &[u8] =
    b"Single-product Company AI source bundle; this is not the complete monorepo.\n\
The root project metadata and lock support this product profile.\n\
Install from the extracted root: uv sync --frozen --no-dev --extra company-ai-access\n\
Start with examples/company_ai_access/README.md and docs/company-ai-codex-design.md.\n\
Sign all Windows scripts using the included signing workflow before distribution.\n\
No runtime configuration, enrollment credential, registry or provider secret is included.\n\
Codex remains disabled until a qualified release/catalog/model policy is configured.\n";

#[derive(Args)]
pub(crate) struct Release {
    #[arg(long)]
    version: String,
    #[arg(long)]
    portal: String,
    #[arg(long)]
    output: PathBuf,
    /// Public application checkout (defaults to the current directory).
    #[arg(long, default_value = ".")]
    source_root: PathBuf,
}

#[derive(Serialize)]
struct ManifestFile {
    name: String,
    sha256: String,
    bytes: usize,
}

#[derive(Serialize)]
struct Manifest<'a> {
    version: &'a str,
    portal: &'a str,
    signed: bool,
    files: Vec<ManifestFile>,
}

/// Preserve input order, Unix file attributes and zlib level used by Python's zipfile.
pub(crate) fn source_zip<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    date: (u16, u8, u8),
) -> Result<Vec<u8>> {
    let stamp = DateTime::from_date_and_time(date.0, date.1, date.2, 0, 0, 0)?;
    let options = SimpleFileOptions::default()
        .last_modified_time(stamp)
        .unix_permissions(0o644)
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(6));
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in files {
        // Python reserves a ZIP64 header when the size plus 5% may exceed 2 GiB.
        let zip64 = (data.len() as u128) * 105 > 100 * i32::MAX as u128;
        archive.start_file(name, options.large_file(zip64))?;
        archive.write_all(data)?;
    }
    Ok(archive.finish()?.into_inner())
}

// Descend only into real directories. The deployment subtree has its own
// reviewed list of individual source files in PUBLIC_FILES.
fn discover(root: &Path, dir: &Path, files: &mut BTreeSet<PathBuf>) -> Result<()> {
    let package = Path::new(PACKAGE);
    for entry in fs::read_dir(root.join(dir))? {
        let entry = entry?;
        let relative = dir.join(entry.file_name());
        let kind = entry.file_type()?;
        if dir == package && (entry.file_name() == "windows" || entry.file_name() == "ui") {
            ensure!(
                !kind.is_symlink(),
                "release asset directory must not be a symlink"
            );
        }
        if kind.is_dir() {
            if entry.file_name() != "deployment" {
                discover(root, &relative, files)?;
            }
            continue;
        }
        let name = entry.file_name();
        let name = name.as_bytes();
        let python = name.ends_with(b".py") && entry.path().is_file();
        let windows = dir == package.join("windows") && name.ends_with(b".ps1");
        let ui = dir == package.join("ui") && (name.ends_with(b".html") || name.ends_with(b".js"));
        if python || windows || ui {
            files.insert(relative);
        }
    }
    Ok(())
}

pub(crate) fn public_source(root: &File, relative: &Path) -> Result<Vec<u8>> {
    // Hold each directory open while resolving its child. A symlink replacing
    // a directory during the build must not introduce private files.
    let mut file = root.try_clone()?;
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        let name = CString::new(component.as_os_str().as_bytes())?;
        let mut flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        if components.peek().is_some() {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: file owns the parent fd, name is a NUL-terminated component,
        // and these flags require no mode argument. openat returns a new fd.
        let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        file = unsafe { File::from_raw_fd(fd) };
    }
    ensure!(
        file.metadata()?.is_file(),
        "release source must be a regular file"
    );
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    Ok(data)
}

fn set_portal(data: &mut Vec<u8>, portal: &str) -> Result<()> {
    let mut positions = data
        .windows(DEFAULT_PORTAL.len())
        .enumerate()
        .filter_map(|(i, word)| (word == DEFAULT_PORTAL).then_some(i));
    let position = positions.next().context("missing setup portal template")?;
    ensure!(
        positions.next().is_none(),
        "ambiguous setup portal template"
    );
    data.splice(
        position..position + DEFAULT_PORTAL.len(),
        format!("[string]$Portal = '{portal}'").bytes(),
    );
    Ok(())
}

pub(crate) fn run(args: Release) -> Result<()> {
    ensure!(
        Regex::new(r"\A\d+\.\d+\.\d+(?:-[A-Za-z0-9.-]+)?\z")?.is_match(&args.version)
            && PORTALS.contains(&args.portal.as_str()),
        "invalid release version or portal"
    );
    let root = args.source_root.canonicalize()?;
    let source_directory = File::open(&root)?;
    let package = Path::new(PACKAGE);
    let mut sources: BTreeSet<PathBuf> = PUBLIC_FILES.lines().map(PathBuf::from).collect();
    sources.extend(["README.md", "codex-models.example.json"].map(|name| package.join(name)));
    // Older source checkouts contain only README.md.
    for translated in [
        PathBuf::from("README-zh-tw.md"),
        package.join("README-zh-tw.md"),
    ] {
        match fs::symlink_metadata(root.join(&translated)) {
            Ok(_) => {
                sources.insert(translated);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    discover(&root, package, &mut sources)?;
    let mut files = Vec::new();
    let mut manifest = Manifest {
        version: &args.version,
        portal: &args.portal,
        signed: false,
        files: Vec::new(),
    };
    for relative in sources {
        let name = relative
            .to_str()
            .context("release source name is not UTF-8")?
            .to_owned();
        let mut data = public_source(&source_directory, &relative)?;
        if name == SETUP {
            set_portal(&mut data, &args.portal)?;
        }
        manifest.files.push(ManifestFile {
            name: name.clone(),
            sha256: format!("{:x}", Sha256::digest(&data)),
            bytes: data.len(),
        });
        files.push((name, data));
    }
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    manifest_bytes.push(b'\n');
    files.push(("release.json".to_string(), manifest_bytes));
    files.push(("README-release.txt".to_string(), RELEASE_README.to_vec()));
    let data = source_zip(
        files
            .iter()
            .map(|(name, data)| (name.as_str(), data.as_slice())),
        (2026, 1, 1),
    )?;
    let directory = args
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut output = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o666))
        .tempfile_in(directory)?;
    output.write_all(&data)?;
    output.as_file().sync_all()?;
    output.persist_noclobber(&args.output)?;
    println!(
        "{}",
        serde_json::json!({
            "output": args.output, "source_files": manifest.files.len(), "sha256": format!("{:x}", Sha256::digest(data))
        })
    );
    Ok(())
}
