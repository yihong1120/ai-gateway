//! Privileged deployment paths are accessed relative to open directory handles.
use anyhow::{Result, bail, ensure};
use serde::Serialize;
use std::{
    fs::{self, DirBuilder, File, FileTimes, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
};

pub(super) type Owner = (u32, u32);

pub(in crate::production_upgrade) fn fd_path(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

pub(super) fn set_owner(file: &File, owner: Owner) -> Result<()> {
    let meta = file.metadata()?;
    if (meta.uid(), meta.gid()) != owner
        && unsafe { libc::fchown(file.as_raw_fd(), owner.0, owner.1) } != 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

fn open_directory(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

pub(in crate::production_upgrade) fn directory(
    path: &Path,
    create: Option<(u32, Owner)>,
) -> Result<File> {
    ensure!(path.is_absolute(), "deployment path must be absolute");
    let mut dir = File::open("/")?;
    for part in path.components() {
        match part {
            Component::RootDir => continue,
            Component::Normal(name) => {
                let child = fd_path(&dir).join(name);
                dir = match open_directory(&child) {
                    Ok(f) => f,
                    Err(e) if e.kind() == ErrorKind::NotFound && create.is_some() => {
                        let (mode, owner) = create.unwrap();
                        DirBuilder::new().mode(mode).create(&child)?;
                        let f = open_directory(&child)?;
                        set_owner(&f, owner)?;
                        f.set_permissions(fs::Permissions::from_mode(mode))?;
                        f
                    }
                    Err(e) => return Err(e.into()),
                };
            }
            _ => bail!("unexpected deployment path component"),
        }
    }
    Ok(dir)
}

pub(super) fn exclusive_dir(path: &Path, owner: Owner) -> Result<File> {
    let parent = directory(path.parent().unwrap(), Some((0o700, owner)))?;
    let entry = fd_path(&parent).join(path.file_name().unwrap());
    DirBuilder::new().mode(0o700).create(&entry)?;
    let f = open_directory(&entry)?;
    set_owner(&f, owner)?;
    f.set_permissions(fs::Permissions::from_mode(0o700))?;
    Ok(f)
}

pub(super) fn read(path: &Path) -> Result<(Vec<u8>, fs::Metadata)> {
    let dir = directory(path.parent().unwrap(), None)?;
    let mut f = super::super::file(&fd_path(&dir).join(path.file_name().unwrap()))?;
    let meta = f.metadata()?;
    let mut data = Vec::new();
    f.read_to_end(&mut data)?;
    Ok((data, meta))
}

pub(super) fn write(path: &Path, data: &[u8], owner: Owner, mode: u32) -> Result<()> {
    let dir = directory(path.parent().unwrap(), Some((0o755, owner)))?;
    let parent = fd_path(&dir);
    let entry = parent.join(path.file_name().unwrap());
    match fs::symlink_metadata(&entry) {
        Ok(md) => ensure!(md.is_file(), "existing deployment target must be regular"),
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let mut tmp = tempfile::NamedTempFile::new_in(&parent)?;
    tmp.write_all(data)?;
    set_owner(tmp.as_file(), owner)?;
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    tmp.as_file().sync_all()?;
    tmp.persist(entry)?;
    dir.sync_all()?;
    Ok(())
}

pub(super) fn remove(path: &Path) -> Result<()> {
    let inner = || -> Result<()> {
        let dir = directory(path.parent().unwrap(), None)?;
        fs::remove_file(fd_path(&dir).join(path.file_name().unwrap()))?;
        dir.sync_all()?;
        Ok(())
    };
    match inner() {
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            Ok(())
        }
        other => other,
    }
}

#[derive(Serialize)]
pub(super) struct Receipt {
    path: PathBuf,
    exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    backup: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<u32>,
}

pub(super) fn receipts(targets: &[&Path], backup: &Path, root: Owner) -> Result<Vec<Receipt>> {
    let mut list = vec![];
    for (i, path) in targets.iter().enumerate() {
        let mut item = Receipt {
            path: path.to_path_buf(),
            exists: false,
            backup: None,
            uid: None,
            gid: None,
            mode: None,
        };
        match read(path) {
            Ok((bytes, m)) => {
                let saved = backup.join(i.to_string());
                write(&saved, &bytes, root, 0o600)?;
                item.exists = true;
                item.backup = Some(saved);
                item.uid = Some(m.uid());
                item.gid = Some(m.gid());
                item.mode = Some(m.mode() & 0o777);
            }
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
            {
                ()
            }
            Err(e) => return Err(e),
        }
        list.push(item);
    }
    write(
        &backup.join("receipt.json"),
        &super::json_bytes(&list)?,
        root,
        0o600,
    )?;
    Ok(list)
}

pub(super) fn restore(list: &[Receipt]) -> Result<()> {
    let mut failed = false;
    for item in list.iter().rev() {
        let result = match &item.backup {
            Some(saved) => read(saved).and_then(|(data, _)| {
                write(
                    &item.path,
                    &data,
                    (item.uid.unwrap(), item.gid.unwrap()),
                    item.mode.unwrap(),
                )
            }),
            None => remove(&item.path),
        };
        failed |= result.is_err();
    }
    ensure!(!failed, "deployment file rollback was incomplete");
    Ok(())
}

pub(super) fn backup_tree(source: &Path, dest: &Path, owner: Owner) -> Result<()> {
    let input = directory(source, None)?;
    let output = exclusive_dir(dest, owner)?;
    for entry in fs::read_dir(fd_path(&input))? {
        let entry = entry?;
        let name = entry.file_name();
        let from = source.join(&name);
        let to = dest.join(name);
        if entry.file_type()?.is_dir() {
            backup_tree(&from, &to, owner)?;
        } else {
            let mut src = super::super::file(&entry.path())?;
            let meta = src.metadata()?;
            let mut dst = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(to)?;
            std::io::copy(&mut src, &mut dst)?;
            dst.set_permissions(fs::Permissions::from_mode(meta.mode() & 0o777))?;
            dst.set_times(
                FileTimes::new()
                    .set_modified(meta.modified()?)
                    .set_accessed(meta.accessed()?),
            )?;
            dst.sync_all()?;
        }
    }
    output.sync_all()?;
    Ok(())
}
