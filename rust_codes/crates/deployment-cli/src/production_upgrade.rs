//! Verify an operator-pinned Company AI production archive and stage its nginx configuration.
mod live;
use live::files::{directory, fd_path};

use anyhow::{Result, bail, ensure};
use clap::Subcommand;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
};
use tempfile::{Builder, NamedTempFile};
use zip::ZipArchive;

const ORIGIN: &str = "https://changdar-server.mooo.com";
const WINDOWS: &str = "examples/company_ai_access/windows";
const PROOF: &str = "docs/company-ai-internal-signing/linux-verification.json";
const HELPER: &str = "Get-CompanyAIKey.ps1";

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    action: Operation,
}
#[derive(Subcommand)]
enum Operation {
    /// Apply the release on the verified production B host.
    Apply {
        #[command(flatten)]
        source: Source,
        #[arg(long)]
        codex_release: String,
        #[arg(long)]
        smoke_source: PathBuf,
    },
    /// Check a saved production public-BFF acceptance receipt against this release.
    VerifySmoke {
        #[command(flatten)]
        source: Source,
        #[arg(long)]
        receipt: PathBuf,
    },
    /// Verify a release and write a new release directory plus a separate nginx candidate.
    Stage {
        #[command(flatten)]
        source: Source,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        nginx_input: PathBuf,
        #[arg(long)]
        nginx_output: PathBuf,
    },
}
#[derive(clap::Args)]
struct Source {
    #[arg(long)]
    archive: PathBuf,
    /// Expected SHA-256 supplied independently by the release operator.
    #[arg(long)]
    sha256: String,
    #[arg(long, default_value = "1.1.3")]
    source_version: String,
}
#[derive(Deserialize)]
struct Manifest {
    version: String,
    portal: String,
    #[serde(default)]
    signed: bool,
    files: Vec<Entry>,
}
#[derive(Deserialize)]
struct Entry {
    name: String,
    bytes: u64,
    sha256: String,
}
struct Verified {
    version: String,
    signed: bool,
    antigravity: bool,
    installer: bool,
    count: usize,
}

fn file(path: &Path) -> Result<File> {
    let input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(input.metadata()?.is_file(), "expected a regular input file");
    Ok(input)
}
fn version(version: &str) -> bool {
    let parts: Vec<_> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}
fn hash_text(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
        && name
            .split('/')
            .all(|s| !s.is_empty() && s != "." && s != "..")
        && Path::new(name)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}
fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}
struct AnchoredPath {
    parent: File,
    entry: PathBuf,
}
impl AnchoredPath {
    fn open(path: &Path, output: bool) -> Result<Self> {
        let path = std::path::absolute(path)?;
        let name = path
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("expected a filename"))?;
        let owner = unsafe { (libc::geteuid(), libc::getegid()) };
        let parent = directory(parent(&path), output.then_some((0o755, owner)))?;
        if output && owner.0 == 0 {
            // The restored service user must never be able to replace a privileged
            // writer's new files or staging-directory name inside this directory.
            let meta = parent.metadata()?;
            ensure!(
                meta.uid() == 0 && (meta.mode() & 0o022 == 0 || meta.mode() & 0o1000 != 0),
                "privileged outputs require a root-owned, protected parent directory"
            );
        }
        let entry = fd_path(&parent).join(name);
        Ok(Self { parent, entry })
    }
}
fn input_file(path: &Path) -> Result<File> {
    file(&AnchoredPath::open(path, false)?.entry)
}
fn build_subdirs(root: &Path, relative: &Path) -> Result<()> {
    let mut path = root.to_owned();
    for part in relative.components() {
        ensure!(
            matches!(part, Component::Normal(_)),
            "invalid release directory"
        );
        path.push(part);
        match fs::create_dir(&path) {
            Ok(()) => fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => ensure!(
                fs::symlink_metadata(&path)?.is_dir(),
                "conflicting release directory"
            ),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
fn absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => bail!("use a new output path"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
fn publish_dir(source: &Path, dest: &Path) -> Result<()> {
    let a = CString::new(source.as_os_str().as_bytes())?;
    let b = CString::new(dest.as_os_str().as_bytes())?;
    // Renaming an empty existing directory would overwrite someone else's staging tree.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
fn copy_hash(mut from: impl Read, mut into: impl Write) -> Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut n = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = from.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        into.write_all(&buffer[..count])?;
        n += count as u64;
    }
    Ok((n, format!("{:x}", hash.finalize())))
}

fn duplicate_headers(mut input: File, offset: u64, expected: usize) -> Result<()> {
    // ZipArchive indexes by filename. Its name map can collapse duplicate central headers.
    input.seek(SeekFrom::Start(offset))?;
    let mut seen = BTreeSet::new();
    loop {
        let mut tag = [0; 4];
        input.read_exact(&mut tag)?;
        if tag != *b"PK\x01\x02" {
            break;
        }
        let mut fixed = [0; 42];
        input.read_exact(&mut fixed)?;
        let size = |i| u16::from_le_bytes([fixed[i], fixed[i + 1]]) as usize;
        let mut name = vec![0; size(24)];
        input.read_exact(&mut name)?;
        ensure!(seen.insert(name), "duplicate archive path");
        input.seek(SeekFrom::Current((size(26) + size(28)) as i64))?;
    }
    ensure!(seen.len() == expected, "archive directory mismatch");
    Ok(())
}
fn verify_installer(root: &Path, manifest: &Manifest) -> Result<bool> {
    let windows = root.join(WINDOWS);
    if !windows.join("Start-CompanyAntigravity.ps1").is_file() {
        return Ok(false);
    }
    ensure!(
        manifest.signed
            && windows.join("changdar-ai-setup.exe").is_file()
            && root.join(PROOF).is_file(),
        "Antigravity requires a signed release and verified installer"
    );
    let verified: Value = serde_json::from_reader(file(&root.join(PROOF))?)?;
    let mut names = vec!["changdar-ai-setup.exe".to_owned()];
    for entry in fs::read_dir(windows)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid Windows entry"))?;
        if name.ends_with(".ps1") {
            names.push(name);
        }
    }
    ensure!(
        names
            .iter()
            .all(|n| verified[n]["exit_code"].as_i64() == Some(0)),
        "missing successful Windows signature verification"
    );
    Ok(true)
}
fn extract(source: &Source, root: &Path) -> Result<Verified> {
    ensure!(
        version(&source.source_version) && hash_text(&source.sha256),
        "invalid release version or expected SHA-256"
    );
    let mut snapshot = tempfile::tempfile()?;
    let (_, digest) = copy_hash(input_file(&source.archive)?, &mut snapshot)?;
    ensure!(digest == source.sha256, "source archive checksum mismatch");
    snapshot.seek(SeekFrom::Start(0))?;
    let headers = snapshot.try_clone()?;
    let mut zip = ZipArchive::new(snapshot)?;
    duplicate_headers(headers, zip.central_directory_start(), zip.len())?;
    ensure!(
        !zip.has_overlapping_files()?,
        "archive contains overlapping file data"
    );
    let mut names = BTreeSet::new();
    for i in 0..zip.len() {
        let f = zip.by_index(i)?;
        let name = std::str::from_utf8(f.name_raw())?;
        let kind = f.unix_mode().unwrap_or(0) & libc::S_IFMT;
        ensure!(
            valid_name(name)
                && f.is_file()
                && !f.encrypted()
                && matches!(kind, 0 | libc::S_IFREG)
                && names.insert(name.to_owned()),
            "invalid or repeated archive entry"
        );
    }
    let manifest: Manifest = serde_json::from_reader(zip.by_name("release.json")?)?;
    ensure!(
        manifest.version == source.source_version && manifest.portal == ORIGIN,
        "unexpected production release"
    );
    let expected: BTreeMap<_, _> = manifest
        .files
        .iter()
        .map(|e| (e.name.as_str(), e))
        .collect();
    ensure!(
        expected.len() == manifest.files.len()
            && !expected.contains_key("release.json")
            && expected
                .iter()
                .all(|(n, e)| names.contains(*n) && hash_text(&e.sha256))
            && names.iter().all(|n| n == "release.json"
                || n == "README-release.txt"
                || expected.contains_key(n.as_str())),
        "archive contents differ from the release manifest"
    );
    for name in names {
        let path = root.join(&name);
        build_subdirs(root, Path::new(&name).parent().unwrap())?;
        let f = zip.by_name(&name)?;
        let count = f.size();
        if let Some(entry) = expected.get(name.as_str()) {
            ensure!(entry.bytes == count, "release manifest size mismatch");
        }
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&path)?;
        let (size, sha) = copy_hash(f.take(count.saturating_add(1)), &mut out)?;
        ensure!(
            size == count && expected.get(name.as_str()).is_none_or(|e| e.sha256 == sha),
            "release manifest checksum mismatch"
        );
        out.set_permissions(fs::Permissions::from_mode(0o644))?;
        out.sync_all()?;
    }
    let antigravity = verify_installer(root, &manifest)?;
    Ok(Verified {
        version: manifest.version,
        signed: manifest.signed,
        antigravity,
        installer: root.join(WINDOWS).join("changdar-ai-setup.exe").is_file(),
        count: manifest.files.len(),
    })
}

fn nginx_config(input: &str) -> Result<String> {
    let block =
        Regex::new(r"(?ms)^location = /company-ai/downloads/Get-CompanyAIKey\.ps1 \{\n.*?^\}")?;
    let helper: Vec<_> = block.find_iter(input).collect();
    ensure!(
        helper.len() == 1
            && helper[0].as_str().lines().any(|line| line
                .split('#')
                .next()
                .unwrap_or_default()
                .trim()
                == "proxy_pass http://127.0.0.1:8013;"),
        "expected one existing private helper download route"
    );
    let source = helper[0].as_str();
    let mut output = input.to_owned();
    for name in ["Start-CompanyCodex.ps1", "changdar-ai-setup.exe"] {
        let route = source.replace(HELPER, name);
        let header = format!("location = /company-ai/downloads/{name} {{");
        if output.contains(&header) {
            ensure!(
                output.matches(&header).count() == 1 && output.contains(&route),
                "existing download location differs from the helper policy"
            );
        } else {
            output.insert_str(helper[0].end(), &format!("\n\n{route}"));
        }
    }
    Ok(output)
}

fn stage(source: &Source, dest: &Path, nginx_input: &Path, nginx_output: &Path) -> Result<Value> {
    let mut nginx = String::new();
    input_file(nginx_input)?.read_to_string(&mut nginx)?;
    let nginx = nginx_config(&nginx)?;
    let target = std::path::absolute(dest)?;
    let candidate = std::path::absolute(nginx_output)?;
    ensure!(
        !candidate.starts_with(&target) && !target.starts_with(&candidate),
        "outputs must be separate new paths"
    );
    let target = AnchoredPath::open(dest, true)?;
    let candidate = AnchoredPath::open(nginx_output, true)?;
    absent(&target.entry)?;
    absent(&candidate.entry)?;
    let tree = Builder::new()
        .prefix(".company-ai-release-")
        .tempdir_in(fd_path(&target.parent))?;
    let tree_fd = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(tree.path())?;
    let release = extract(source, &fd_path(&tree_fd))?;
    let mut new_conf = NamedTempFile::new_in(fd_path(&candidate.parent))?;
    new_conf.write_all(nginx.as_bytes())?;
    new_conf
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    new_conf.as_file().sync_all()?;
    tree_fd.set_permissions(fs::Permissions::from_mode(0o755))?;
    tree_fd.sync_all()?;
    // No-replace publication is required for both outputs. If another caller
    // claims the release name, withdraw only this invocation's candidate.
    let candidate_file = new_conf.persist_noclobber(&candidate.entry)?;
    if let Err(error) = publish_dir(tree.path(), &target.entry) {
        let ours = candidate_file.metadata()?;
        let current = fs::symlink_metadata(&candidate.entry)?;
        if (current.dev(), current.ino()) == (ours.dev(), ours.ino()) {
            fs::remove_file(&candidate.entry)?;
        }
        return Err(error);
    }
    target.parent.sync_all()?;
    candidate.parent.sync_all()?;
    Ok(
        json!({"version":release.version,"source_sha256":source.sha256,"files":release.count,
        "windows_scripts_signed":release.signed,"antigravity_installer_verified":release.antigravity,
        "windows_installer_present":release.installer,
        "release":dest,"nginx_candidate":nginx_output}),
    )
}

// Names emitted by the public-BFF production smoke with both --require-codex and --model-call.
const SMOKE_CHECKS: &[&str] = &[
    "anonymous_setup_login_returns_to_original_request_and_code",
    "real_production_oidc_pkce_session",
    "production_policy_and_current_ai_membership",
    "codex_enabled_and_shared_model_policy",
    "codex_installation_policy_available_before_enrollment",
    "current_production_admin_role",
    "device_list_contains_no_credentials",
    "anonymous_and_invalid_csrf_denied",
    "cross_origin_mutation_denied",
    "native_start_reports_codex_readiness",
    "native_enrollment_approval_key_delivery_ack_replay_denial",
    "device_model_catalog_and_model_allowlist",
    "codex_catalog_and_responses_scope",
    "real_codex_responses_model_call",
    "revoked_device_denied",
    "windows_setup_disables_daemon_auto_start_for_long_homes",
    "default_both_tools_and_existing_installation_skips_shipped",
    "bff_approval_page_and_production_windows_download",
    "all_three_windows_downloads_match_release",
    "public_router_and_spoofed_provenance_denied",
];
fn check_smoke(report: &Value, antigravity: bool, installer: bool) -> Result<()> {
    ensure!(
        report["environment"] == "production"
            && report["mode"] == "public_bff"
            && report["model_calls"].as_u64() == Some(1)
            && report["disposable_device_revoked_and_key_deleted"] == true,
        "expected a production public BFF model call and completed device revocation"
    );
    let checks = report["checks"]
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("expected production acceptance checks"))?;
    let required = SMOKE_CHECKS
        .iter()
        .copied()
        .chain(antigravity.then_some("antigravity_catalog_route_scope_and_launcher"))
        .chain(installer.then_some("changdar_ai_brand_policy_and_exact_exe_download"));
    ensure!(
        required
            .into_iter()
            .all(|name| checks.get(name).and_then(Value::as_bool) == Some(true))
            && checks.values().all(|v| v.as_bool() == Some(true)),
        "missing or unsuccessful production acceptance check"
    );
    Ok(())
}

pub(crate) fn execute(args: Args) -> Result<()> {
    match args.action {
        Operation::Apply {
            source,
            codex_release,
            smoke_source,
        } => live::execute(&source, &codex_release, &smoke_source)?,
        Operation::VerifySmoke { source, receipt } => {
            let unpacked = tempfile::tempdir()?;
            let release = extract(&source, unpacked.path())?;
            let report: Value = serde_json::from_reader(input_file(&receipt)?)?;
            check_smoke(&report, release.antigravity, release.installer)?;
            println!(
                "{}",
                json!({"version":release.version,"source_sha256":source.sha256,
                "receipt_checks_complete":true,"checks":report["checks"].as_object().unwrap().len()})
            );
        }
        Operation::Stage {
            source,
            output,
            nginx_input,
            nginx_output,
        } => {
            println!("{}", stage(&source, &output, &nginx_input, &nginx_output)?);
        }
    }
    Ok(())
}
