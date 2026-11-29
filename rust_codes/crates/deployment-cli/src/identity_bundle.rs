//! Interoperation with the version-2 identity/BFF source bundle and immutable release trees.
use crate::distribution::public_source;
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Cursor, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use tempfile::{Builder, NamedTempFile};
use zip::ZipArchive;

const PACKAGES: &[&str] = &[
    "identity",
    "bff",
    "db_management",
    "deployment/registry",
    "shared",
];
const ENTRIES: &[&str] = &[
    "examples/__init__.py",
    "examples/deployment/__init__.py",
    "examples/deployment/cli.py",
];
const OBSOLETE: [&str; 2] = ["examples/identity/models.py", "examples/configuration.py"];
const SOURCE: &str = "examples/bff/proxy.py";
const ENTRYPOINT: &str = "examples.db_management.app:app";
const ARCHIVE: &str = "identity-services.zip";
const MANIFEST: &str = "bff-artifact.json";
type Files = BTreeMap<String, Vec<u8>>;

#[derive(clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    action: Operation,
}
#[derive(Subcommand)]
enum Operation {
    Build {
        destination: PathBuf,
        #[arg(long, default_value = ".")]
        source_root: PathBuf,
    },
    Verify {
        directory: PathBuf,
    },
    Stage {
        directory: PathBuf,
        releases: PathBuf,
    },
}

#[derive(Serialize, Deserialize)]
struct Entry {
    bytes: u64,
    name: String,
    sha256: String,
}
#[derive(Serialize, Deserialize)]
struct Manifest {
    bytes: u64,
    entrypoint: String,
    files: Vec<Entry>,
    format: u32,
    obsolete_files: Vec<String>,
    sha256: String,
    source: String,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn allowed(name: &str) -> bool {
    if name.contains('\\')
        || name
            .split('/')
            .any(|component| matches!(component, "" | "." | ".."))
        || OBSOLETE.contains(&name)
    {
        return false;
    }
    ENTRIES.contains(&name)
        || (name.ends_with(".py")
            && PACKAGES.iter().any(|package| {
                name.strip_prefix(&format!("examples/{package}/"))
                    .is_some_and(|rest| {
                        !rest
                            .split('/')
                            .any(|p| matches!(p, "deployment" | "__pycache__"))
                    })
            }))
}
fn directory(path: &Path) -> Result<()> {
    ensure!(
        fs::symlink_metadata(path)?.file_type().is_dir(),
        "Expected a directory without a symlink"
    );
    Ok(())
}
fn read_file(path: &Path) -> Result<Vec<u8>> {
    ensure!(
        fs::symlink_metadata(path)?.file_type().is_file(),
        "Expected a regular file"
    );
    Ok(fs::read(path)?)
}
fn collect(root: &Path, handle: &File, path: &Path, files: &mut Files, staged: bool) -> Result<()> {
    directory(path)?;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let path = entry.path();
        let name = path
            .strip_prefix(root)?
            .to_str()
            .context("Invalid UTF-8 in source path")?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            let skip = !staged
                && matches!(
                    entry.file_name().to_str(),
                    Some("deployment" | "__pycache__")
                );
            if !skip {
                collect(root, handle, &path, files, staged)?;
            }
        } else if staged || allowed(name) {
            ensure!(kind.is_file(), "Bundle path is not a regular file");
            files.insert(name.to_owned(), public_source(handle, Path::new(name))?);
        }
    }
    Ok(())
}

fn pretty(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}
fn temporary(directory: &Path, data: &[u8]) -> Result<NamedTempFile> {
    let mut temp = Builder::new()
        .permissions(fs::Permissions::from_mode(0o666))
        .tempfile_in(directory)?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    Ok(temp)
}
fn build(root: &Path, dest: &Path) -> Result<Value> {
    directory(root)?;
    let handle = File::open(root)?;
    let mut files = Files::new();
    for &name in ENTRIES {
        files.insert(name.into(), public_source(&handle, Path::new(name))?);
    }
    for package in PACKAGES {
        let mut source = root.to_path_buf();
        for piece in std::iter::once("examples").chain(package.split('/')) {
            source.push(piece);
            directory(&source)?;
        }
        collect(root, &handle, &source, &mut files, false)?;
    }
    let archive = crate::distribution::source_zip(
        files.iter().map(|(n, v)| (n.as_str(), v.as_slice())),
        (1980, 1, 1),
    )?;
    let manifest = Manifest {
        bytes: archive.len() as u64,
        entrypoint: ENTRYPOINT.into(),
        files: files
            .into_iter()
            .map(|(name, value)| Entry {
                bytes: value.len() as u64,
                name,
                sha256: digest(&value),
            })
            .collect(),
        format: 2,
        obsolete_files: OBSOLETE.map(str::to_string).to_vec(),
        sha256: digest(&archive),
        source: SOURCE.into(),
    };
    fs::create_dir_all(dest)?;
    directory(dest)?;
    let zip = temporary(dest, &archive)?;
    let metadata = temporary(dest, &pretty(&manifest)?)?;
    let lock = File::open(dest)?;
    lock.lock()?;
    zip.persist(dest.join(ARCHIVE))?;
    metadata.persist(dest.join(MANIFEST))?;
    lock.sync_all()?;
    Ok(serde_json::to_value(manifest)?)
}

struct Bundle {
    metadata: Value,
    files: Files,
    hash: String,
}
impl Bundle {
    fn read(dir: &Path) -> Result<Self> {
        directory(dir)?;
        let lock = File::open(dir)?;
        lock.lock_shared()?;
        let metadata: Value = serde_json::from_slice(&read_file(&dir.join(MANIFEST))?)?;
        let m: Manifest = serde_json::from_value(metadata.clone())?;
        let bytes = read_file(&dir.join(ARCHIVE))?;
        ensure!(
            m.format == 2
                && m.source == SOURCE
                && m.entrypoint == ENTRYPOINT
                && m.obsolete_files == OBSOLETE
                && m.bytes == bytes.len() as u64
                && m.sha256 == digest(&bytes),
            "Identity/BFF bundle does not match its manifest"
        );
        let mut archive = ZipArchive::new(Cursor::new(&bytes))?;
        let expected: BTreeSet<_> = m.files.iter().map(|e| e.name.as_str()).collect();
        ensure!(
            !archive.has_duplicate_names()
                && !expected.is_empty()
                && expected.len() == m.files.len()
                && expected.iter().all(|n| allowed(n))
                && archive.len() == expected.len(),
            "Invalid identity/BFF bundle contents"
        );
        let mut files = Files::new();
        for entry in m.files {
            let f = archive.by_name(&entry.name)?;
            ensure!(
                f.is_file() && !f.is_symlink() && f.size() == entry.bytes,
                "Invalid bundled file"
            );
            let mut data = Vec::new();
            f.take(entry.bytes.saturating_add(1))
                .read_to_end(&mut data)?;
            ensure!(
                data.len() as u64 == entry.bytes && digest(&data) == entry.sha256,
                "Identity/BFF module integrity check failed"
            );
            files.insert(entry.name, data);
        }
        Ok(Self {
            metadata,
            files,
            hash: m.sha256,
        })
    }
    fn verify_tree(&self, target: &Path) -> Result<()> {
        let mut actual = Files::new();
        collect(target, &File::open(target)?, target, &mut actual, true)?;
        let Some(meta) = actual.remove("release.json") else {
            bail!("Missing staged release metadata");
        };
        ensure!(
            serde_json::from_slice::<Value>(&meta)? == self.metadata && actual == self.files,
            "Staged identity/BFF release changed"
        );
        Ok(())
    }
    fn stage(&self, releases: &Path) -> Result<PathBuf> {
        fs::create_dir_all(releases)?;
        directory(releases)?;
        let lock = File::open(releases)?;
        lock.lock()?;
        let target = releases.join(&self.hash);
        match fs::symlink_metadata(&target) {
            Ok(_) => {
                self.verify_tree(&target)?;
                return Ok(target);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        let tmp = Builder::new().prefix(".identity-").tempdir_in(releases)?;
        for (name, data) in &self.files {
            let path = tmp.path().join(name);
            fs::create_dir_all(path.parent().context("Invalid bundle member")?)?;
            fs::write(path, data)?;
        }
        fs::write(tmp.path().join("release.json"), pretty(&self.metadata)?)?;
        if let Err(e) = fs::rename(tmp.path(), &target) {
            if !target.is_dir() {
                return Err(e.into());
            }
            self.verify_tree(&target)?;
        }
        lock.sync_all()?;
        Ok(target)
    }
}

pub(crate) fn run(args: Args) -> Result<()> {
    match args.action {
        Operation::Build {
            destination,
            source_root,
        } => println!("{}", build(&source_root, &destination)?),
        Operation::Verify { directory } => println!("{}", Bundle::read(&directory)?.metadata),
        Operation::Stage {
            directory,
            releases,
        } => println!("{}", Bundle::read(&directory)?.stage(&releases)?.display()),
    }
    Ok(())
}
