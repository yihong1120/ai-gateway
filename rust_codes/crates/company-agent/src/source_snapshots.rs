//! Source snapshots shared by the browser workbench and the Visionnaire chat API.
use anyhow::{ensure, Result};
use fs2::FileExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use uuid::Uuid;
#[derive(Debug)]
pub struct Error(pub u16, pub &'static str);
type Api<T> = std::result::Result<T, Error>;
const DB: Error = Error(503, "暫時無法使用附件目錄。");
const INVALID: Error = Error(422, "附件名稱或格式不正確。");
fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub const MAX_BYTES: usize = 20_000_000;
pub fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 255
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
        && name.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "pdf"
                    | "docx"
                    | "pptx"
                    | "xlsx"
                    | "txt"
                    | "md"
                    | "csv"
                    | "dwg"
                    | "dxf"
                    | "png"
                    | "jpg"
                    | "jpeg"
            )
        })
}
pub fn namespace(dsn: &str, schema: &str) -> Result<String> {
    // Equivalent to the psycopg conninfo fields in SourceSnapshots. Missing
    // values are null (including the port when absent), and Python uses ', '.
    let u = reqwest::Url::parse(dsn)?;
    let text = |s: &str| {
        percent_encoding::percent_decode_str(s)
            .decode_utf8_lossy()
            .into_owned()
    };
    let field = |name: &str, fallback: Option<String>| {
        u.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
            .or(fallback)
    };
    let list = [
        Some(schema.to_owned()),
        field("host", u.host_str().map(text)),
        field("hostaddr", None),
        field("port", u.port().map(|p| p.to_string())),
        field(
            "dbname",
            u.path()
                .strip_prefix('/')
                .filter(|s| !s.is_empty())
                .map(text),
        ),
        field(
            "user",
            (!u.username().is_empty()).then(|| text(u.username())),
        ),
        field("service", None),
    ];
    ensure!(
        list.iter().flatten().all(|s| s.is_ascii()),
        "source namespace requires an ASCII PostgreSQL connection identity"
    );
    let encoded = list
        .iter()
        .map(serde_json::to_string)
        .collect::<Result<Vec<_>, _>>()?
        .join(", ");
    Ok(digest(format!("[{encoded}]")))
}
fn private_dir(path: &Path) -> std::io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    let md = fs::symlink_metadata(path)?;
    if !md.is_dir() || md.permissions().mode() & 0o077 != 0 {
        return Err(std::io::Error::other("private directory required"));
    }
    Ok(())
}
pub struct Snapshot {
    pub id: String,
    pub manifest: Vec<Value>,
    pub hashes: Vec<(String, String)>,
    pending: PathBuf,
    directory: PathBuf,
    _lease: File,
}
impl Snapshot {
    pub fn prepare(root: &Path, uploads: &Path, namespace: &str, files: &[Value]) -> Api<Self> {
        Self::with_images(
            root,
            uploads,
            namespace,
            files,
            &std::collections::HashMap::new(),
        )
    }
    pub fn with_images(
        root: &Path,
        uploads: &Path,
        namespace: &str,
        files: &[Value],
        images: &std::collections::HashMap<usize, Vec<u8>>,
    ) -> Api<Self> {
        if files.len() > 20 {
            return Err(INVALID);
        }
        private_dir(root).map_err(|_| DB)?;
        let pending = root.join(".pending");
        private_dir(&pending).map_err(|_| DB)?;
        let pending = pending.join(namespace);
        private_dir(&pending).map_err(|_| DB)?;
        let id = Uuid::new_v4().to_string();
        let marker = pending.join(format!("{id}.json"));
        let staging = root.join(format!(".preparing_{id}"));
        let directory = root.join(&id);
        let mut lease = OpenOptions::new()
            .mode(0o600)
            .create_new(true)
            .read(true)
            .write(true)
            .open(&marker)
            .map_err(|_| DB)?;
        FileExt::lock_exclusive(&lease).map_err(|_| DB)?;
        let stamp = |f: &mut File, state: &str| -> std::io::Result<()> {
            use std::io::Seek;
            f.rewind()?;
            f.set_len(0)?;
            f.write_all(
                json!({"version":1,"namespace":namespace,"id":id,"state":state})
                    .to_string()
                    .as_bytes(),
            )?;
            f.sync_all()
        };
        let mut manifest = Vec::new();
        let mut hashes = Vec::new();
        let prepared = (|| -> Api<()> {
            stamp(&mut lease, "preparing").map_err(|_| DB)?;
            File::open(&pending)
                .and_then(|f| f.sync_all())
                .map_err(|_| DB)?;
            DirBuilder::new()
                .mode(0o700)
                .create(&staging)
                .map_err(|_| DB)?;
            let mut total = 0;
            for (index, file) in files.iter().enumerate() {
                let name = file["name"]
                    .as_str()
                    .filter(|s| name_ok(s))
                    .ok_or(INVALID)?;
                let data = if let Some(bytes) = images.get(&index) {
                    bytes.clone()
                } else {
                    let path = Path::new(file["path"].as_str().ok_or(DB)?);
                    if path.parent().and_then(|p| p.canonicalize().ok())
                        != Some(uploads.canonicalize().map_err(|_| DB)?)
                    {
                        return Err(Error(409, "附件不在私有上傳目錄。"));
                    }
                    let input = OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                        .open(path)
                        .map_err(|_| DB)?;
                    if !input.metadata().map_err(|_| DB)?.is_file() {
                        return Err(DB);
                    }
                    let mut data = Vec::new();
                    input
                        .take((MAX_BYTES + 1) as u64)
                        .read_to_end(&mut data)
                        .map_err(|_| DB)?;
                    data
                };
                total += data.len();
                if total > 50_000_000 || data.is_empty() {
                    return Err(INVALID);
                }
                let hash = digest(&data);
                if file["size"]
                    .as_u64()
                    .is_some_and(|n| n != data.len() as u64)
                    || data.len() > MAX_BYTES
                    || file["hash"]
                        .as_str()
                        .is_some_and(|expected| !expected.is_empty() && expected != hash)
                {
                    return Err(Error(409, "附件內容已變更。"));
                }
                let filename = format!(
                    "input_{}.{}",
                    index + 1,
                    name.rsplit_once('.').unwrap().1.to_ascii_lowercase()
                );
                let mut output = OpenOptions::new()
                    .create_new(true)
                    .mode(0o600)
                    .write(true)
                    .open(staging.join(&filename))
                    .map_err(|_| DB)?;
                output
                    .write_all(&data)
                    .and_then(|_| output.sync_all())
                    .map_err(|_| DB)?;
                manifest.push(json!({"path":filename,"display_name":name}));
                hashes.push((name.to_owned(), hash));
            }
            File::open(&staging)
                .and_then(|f| f.sync_all())
                .map_err(|_| DB)?;
            fs::rename(&staging, &directory).map_err(|_| DB)?;
            File::open(root)
                .and_then(|f| f.sync_all())
                .map_err(|_| DB)?;
            stamp(&mut lease, "ready").map_err(|_| DB)?;
            Ok(())
        })();
        if let Err(e) = prepared {
            let _ = fs::remove_dir_all(staging);
            let _ = fs::remove_dir_all(&directory);
            let _ = fs::remove_file(marker);
            return Err(e);
        }
        Ok(Self {
            id,
            manifest,
            hashes,
            pending: marker,
            directory,
            _lease: lease,
        })
    }
    pub fn registered(&self) {
        let _ = fs::remove_file(&self.pending);
    }
    pub fn discard(&self) {
        if fs::remove_dir_all(&self.directory).is_ok() {
            self.registered()
        }
    }
}
