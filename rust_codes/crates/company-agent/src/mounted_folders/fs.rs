//! Open every component against a held directory descriptor. Publishing never replaces a name.
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::{
    ffi::CString,
    fs::{File, Metadata, OpenOptions},
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
};
const MAX: u64 = 20_000_000;
pub type Identity = [u64; 2];
pub fn identity(dir: &File) -> Result<Identity> {
    let m = dir.metadata()?;
    Ok([m.dev(), m.ino()])
}
fn procfd(fd: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}
fn open_dir(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?)
}
pub fn root(path: &str) -> Result<File> {
    ensure!(
        path.starts_with('/') && path.split('/').any(|c| !c.is_empty()),
        "invalid configured directory"
    );
    let mut dir = open_dir(Path::new("/"))?;
    for c in path.split('/').filter(|c| !c.is_empty()) {
        ensure!(c != "." && c != "..", "relative root component");
        dir = open_dir(&procfd(&dir).join(c))?;
    }
    Ok(dir)
}
fn parts(path: &str) -> Result<Vec<&str>> {
    let p: Vec<_> = path.split('/').collect();
    ensure!(
        path.chars().count() <= 1000
            && !path.contains(['\\', ':'])
            && p.iter()
                .all(|s| !s.is_empty() && !s.starts_with('.') && !s.chars().any(|c| c < ' ')),
        "invalid relative path"
    );
    Ok(p)
}
fn parent<'a>(mut root: File, path: &'a str) -> Result<(File, &'a str)> {
    let p = parts(path)?;
    for c in &p[..p.len() - 1] {
        root = open_dir(&procfd(&root).join(c))?;
    }
    Ok((root, p[p.len() - 1]))
}
fn version(m: &Metadata) -> (u64, u64, i64, i64, i64, i64) {
    (
        m.len(),
        m.nlink(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}
pub fn read(root: File, path: &str) -> Result<Vec<u8>> {
    let (dir, name) = parent(root, path)?;
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(procfd(&dir).join(name))?;
    let m = f.metadata()?;
    ensure!(
        m.is_file() && m.nlink() == 1 && m.len() <= MAX,
        "invalid file"
    );
    let mut buf = Vec::with_capacity(m.len() as usize);
    (&f).take(MAX + 1).read_to_end(&mut buf)?;
    ensure!(
        buf.len() as u64 == m.len() && version(&m) == version(&f.metadata()?),
        "file changed"
    );
    Ok(buf)
}
pub fn destination(root: File, path: &str) -> Result<(File, String)> {
    let (dir, name) = parent(root, path)?;
    match std::fs::symlink_metadata(procfd(&dir).join(name)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((dir, name.to_owned())),
        _ => anyhow::bail!("destination unavailable"),
    }
}
pub fn publish(dir: &File, name: &str, bytes: &[u8]) -> Result<()> {
    ensure!(
        parts(name)?.len() == 1 && bytes.len() as u64 <= MAX,
        "invalid publish data"
    );
    let parent = procfd(dir);
    let mut staged = tempfile::Builder::new()
        .prefix(".company-agent-")
        .tempfile_in(&parent)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    // Link the open file descriptor, so another process cannot substitute a file
    // by changing the hidden staging name. linkat never replaces an existing destination.
    let from = CString::new(procfd(staged.as_file()).as_os_str().as_encoded_bytes())?;
    let to = CString::new(name)?;
    let result = unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            from.as_ptr(),
            dir.as_raw_fd(),
            to.as_ptr(),
            libc::AT_SYMLINK_FOLLOW,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    staged.close()?;
    dir.sync_all()?;
    Ok(())
}
pub fn scan(dir: &File) -> Result<(Vec<Value>, bool)> {
    let mut items = Vec::new();
    let mut budget = 300;
    let mut incomplete = false;
    walk(dir, "", 0, &mut budget, &mut items, &mut incomplete)?;
    items.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    Ok((items, incomplete))
}
fn walk(
    dir: &File,
    prefix: &str,
    depth: u8,
    budget: &mut usize,
    items: &mut Vec<Value>,
    incomplete: &mut bool,
) -> Result<()> {
    for entry in std::fs::read_dir(procfd(dir))? {
        if *budget == 0 {
            *incomplete = true;
            break;
        }
        *budget -= 1;
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = format!("{prefix}{name}");
        if parts(&path).is_err() {
            continue;
        }
        let m = std::fs::symlink_metadata(entry.path())?;
        if m.is_dir() {
            if depth >= 8 {
                *incomplete = true;
                continue;
            }
            let child = open_dir(&entry.path())?;
            walk(
                &child,
                &format!("{path}/"),
                depth + 1,
                budget,
                items,
                incomplete,
            )?;
        } else if m.is_file() && m.nlink() == 1 {
            items.push(json!({"path":path,"bytes":m.len(),"mtime_ns":m.mtime().saturating_mul(1_000_000_000).saturating_add(m.mtime_nsec())}));
        }
    }
    Ok(())
}
