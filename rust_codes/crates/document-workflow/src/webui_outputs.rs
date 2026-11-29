//! Owner-scoped storage for native workers sharing the stock WebUI local upload directory.
use crate::{Result, catalog::OutputCatalog, invalid, receipts::OutputReceipt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub fn uploads_root() -> Result<PathBuf> {
    if std::env::var_os("STORAGE_PROVIDER").is_some_and(|s| s != "local") {
        return Err(invalid("背景交付需要本機 WebUI 檔案儲存。"));
    }
    let path = if let Some(path) = std::env::var_os("UPLOAD_DIR") {
        PathBuf::from(path)
    } else {
        PathBuf::from(
            std::env::var_os("DATA_DIR").ok_or_else(|| invalid("WebUI 資料目錄未設定。"))?,
        )
        .join("uploads")
    };
    if !path.is_absolute() || !path.symlink_metadata()?.is_dir() {
        return Err(invalid("WebUI 上傳目錄無效。"));
    }
    Ok(path.canonicalize()?)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Clone, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    length: u64,
    changed: (i64, i64),
    modified: (i64, i64),
}
impl From<&std::fs::Metadata> for Identity {
    fn from(meta: &std::fs::Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            length: meta.len(),
            changed: (meta.ctime(), meta.ctime_nsec()),
            modified: (meta.mtime(), meta.mtime_nsec()),
        }
    }
}
#[derive(Clone, PartialEq)]
pub struct SourcePin {
    path: PathBuf,
    name: String,
    hash: Option<String>,
    metadata: Value,
    file: Identity,
}
pub struct OwnedSource {
    pub name: String,
    pub generation: Option<String>,
    pub sha256: String,
    pub bytes: Vec<u8>,
    pub meta: Value,
    pub pin: SourcePin,
}

fn open_bytes(path: &Path, limit: u64) -> Result<(File, Identity)> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(invalid("上傳檔案大小或類型無效。"));
    }
    Ok((f, Identity::from(&meta)))
}
fn read_bytes(path: &Path, limit: u64) -> Result<(Identity, Vec<u8>)> {
    let (mut f, initial) = open_bytes(path, limit)?;
    let mut data = Vec::with_capacity(initial.length as usize);
    (&mut f).take(limit + 1).read_to_end(&mut data)?;
    if initial != Identity::from(&f.metadata()?) || data.len() as u64 != initial.length {
        return Err(invalid("上傳檔案已變更。"));
    }
    Ok((initial, data))
}
async fn registry(
    db: &PgPool,
    root: &Path,
    owner: &str,
    id: &str,
) -> Result<(String, PathBuf, Option<String>, Value)> {
    let (name,path,hash,meta):(String,String,Option<String>,Value)=sqlx::query_as(
        "SELECT filename,path,nullif(to_jsonb(f)->>'hash',''),coalesce(meta::jsonb,'{}'::jsonb) FROM file f WHERE id=$1 AND user_id=$2")
        .bind(id).bind(owner).fetch_optional(db).await?.ok_or_else(||invalid("附件已刪除或不屬於本人。"))?;
    let path = PathBuf::from(path);
    if path.parent() != Some(root) {
        return Err(invalid("附件位置無效。"));
    }
    Ok((name, path, hash, meta))
}
fn metadata_pin(meta: &Value) -> Value {
    json!([meta["file_hash"], meta["size"], meta["content_type"]])
}
/// Re-authorise the exact owner, name, declared content and kernel file identity
/// before paid calls and publication. Only the initial snapshot reads the full upload.
pub async fn verify_pin(
    db: &PgPool,
    root: &Path,
    owner: &str,
    id: &str,
    pin: &SourcePin,
) -> Result<()> {
    let (name, path, hash, meta) = registry(db, root, owner, id).await?;
    if name != pin.name
        || path != pin.path
        || hash != pin.hash
        || metadata_pin(&meta) != pin.metadata
    {
        return Err(invalid("本次附件已變更。"));
    }
    let limit = pin.file.length;
    let identity =
        tokio::task::spawn_blocking(move || open_bytes(&path, limit).map(|(_, stat)| stat))
            .await??;
    if identity != pin.file {
        return Err(invalid("本次附件已變更。"));
    }
    Ok(())
}
pub async fn owned_source(
    db: &PgPool,
    root: &Path,
    owner: &str,
    id: &str,
    limit: u64,
) -> Result<OwnedSource> {
    let (name, path, hash, meta) = registry(db, root, owner, id).await?;
    let location = path.clone();
    let (file, bytes) = tokio::task::spawn_blocking(move || read_bytes(&location, limit)).await??;
    let sha256 = digest(&bytes);
    let raw_hash = meta["file_hash"].as_str().filter(|s| !s.is_empty());
    if raw_hash.is_some_and(|s| s != sha256)
        || meta["size"]
            .as_u64()
            .is_some_and(|n| n != bytes.len() as u64)
    {
        return Err(invalid("上傳檔案與註冊的大小或雜湊不符。"));
    }
    let generation = hash.clone().or_else(|| raw_hash.map(str::to_owned));
    let pin = SourcePin {
        path,
        name: name.clone(),
        hash,
        metadata: metadata_pin(&meta),
        file,
    };
    Ok(OwnedSource {
        name,
        generation,
        sha256,
        bytes,
        meta,
        pin,
    })
}

pub async fn read_owned(
    db: &PgPool,
    root: &Path,
    owner: &str,
    id: &str,
    limit: u64,
) -> Result<(String, String, Vec<u8>)> {
    let file = owned_source(db, root, owner, id, limit).await?;
    Ok((file.name, file.sha256, file.bytes))
}

pub fn receipt(
    owner: &str,
    job: &str,
    source: &str,
    kind: &str,
    name: &str,
    part: &str,
    bytes: &[u8],
) -> OutputReceipt {
    // The hosted publisher uses JSON with Python's default separators and ensure_ascii=False.
    let values = [owner, job, source, kind, name, part].map(|s| serde_json::to_string(s).unwrap());
    let identity = format!("[{}]", values.join(", "));
    OutputReceipt {
        id: Uuid::new_v5(&Uuid::NAMESPACE_URL, identity.as_bytes()).to_string(),
        owner: owner.into(),
        state: "writing".into(),
        name: name.into(),
        sha256: digest(bytes),
        source: source.into(),
        kind: kind.into(),
        job: Some(job.into()),
        size: bytes.len() as _,
        path: None,
        revision: 0,
        projection_pending: false,
        review_required: false,
    }
}

pub async fn publish(
    db: &PgPool,
    catalog: &OutputCatalog,
    root: &Path,
    record: &OutputReceipt,
    mime: &str,
    group: &[String],
    bytes: Vec<u8>,
) -> Result<Value> {
    Uuid::parse_str(&record.id)?;
    if record.job.as_deref().is_none_or(str::is_empty)
        || record.size != bytes.len() as u64
        || digest(&bytes) != record.sha256
    {
        return Err(invalid("公文輸出收據與實際檔案不符。"));
    }
    let (existing, started) = catalog.begin_output(record).await?;
    existing.require_same(record)?;
    if !matches!(existing.state.as_str(), "writing" | "unknown" | "stored") {
        return Err(invalid("輸出收據無法交付。"));
    }
    let mut meta = json!({"name":record.name,"size":record.size,"content_type":mime,"file_hash":record.sha256,
        "data":{"generated_by":"official_document_processor_pipe","kind":record.kind,"source_file_id":record.source,"output_job_id":record.job}});
    if !group.is_empty() {
        meta["eip_group_source_ids"] = json!(group);
    }
    if record.kind == "calendar_csv" {
        meta["calendar_csv_format"] = json!("netask-urlencoded-v1");
    }
    let outcome=async {
        if started {
            let path=root.join(&record.id);
            let mut tx=db.begin().await?;
            sqlx::query("INSERT INTO file(id,user_id,filename,path,data,meta,created_at,updated_at) VALUES($1,$2,$3,$4,'{}',$5,extract(epoch from now())::bigint,extract(epoch from now())::bigint)")
                .bind(&record.id).bind(&record.owner).bind(&record.name).bind(path.to_str().ok_or_else(||invalid("無效輸出路徑。"))?).bind(&meta).execute(&mut *tx).await?;
            let parent=root.to_path_buf();
            tokio::task::spawn_blocking(move||->Result<()>{
                let mut f=tempfile::NamedTempFile::new_in(&parent)?;
                f.write_all(&bytes)?;
                f.as_file().sync_all()?;
                f.persist_noclobber(path)?;
                File::open(parent)?.sync_all()?;
                Ok(())
            }).await??;
            tx.commit().await?;
        }
        let saved=owned_source(db,root,&record.owner,&record.id,record.size).await?;
        if saved.name!=record.name || saved.meta["data"]!=meta["data"] || saved.meta["file_hash"]!=record.sha256
            || saved.meta["eip_group_source_ids"]!=meta["eip_group_source_ids"] || saved.sha256!=record.sha256 || saved.bytes.len() as u64!=record.size {
            return Err(invalid("輸出檔案、來源或大小與公文收據不符。"));
        }
        Ok(())
    }.await;
    if existing.state != "stored" {
        let state = if outcome.is_ok() { "stored" } else { "unknown" };
        if catalog
            .mark_output(&existing, state)
            .await?
            .is_none_or(|r| r.state != state)
        {
            return Err(invalid("無法核對公文輸出狀態。"));
        }
    }
    outcome?;
    Ok(
        json!({"id":record.id,"name":record.name,"url":format!("/api/v1/files/{}/content?attachment=true",record.id),"kind":record.kind}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checks_regular_file_without_following_symlinks_or_truncating() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("stock-original.pdf");
        std::fs::write(&file, b"document").unwrap();
        assert_eq!(read_bytes(&file, 8).unwrap().1, b"document");
        assert!(read_bytes(&file, 7).is_err());
        let link = dir.path().join("changed");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(read_bytes(&link, 8).is_err());
    }
}

#[cfg(test)]
mod postgres_contract {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    #[ignore = "uses an isolated postgres_fixture cluster with EIP migrations applied"]
    async fn reconcile_an_interrupted_publish_without_creating_a_second_file() -> Result<()> {
        let dsn = std::env::var("RUST_DOCUMENT_TEST_DATABASE_URL")?;
        assert!(dsn.starts_with(
            "postgresql://fixture@localhost:15432/postgres?host=/tmp/native-contract-"
        ));
        let db = PgPool::connect(&dsn).await?;
        sqlx::query("CREATE TABLE file (id text PRIMARY KEY,user_id text,filename text,path text,hash text,data json,meta json,created_at bigint,updated_at bigint)")
            .execute(&db).await?;
        let dir = tempfile::tempdir()?;
        let key = dir.path().join("automation.key");
        std::fs::write(&key, fernet::Fernet::generate_key())?;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
        let catalog = OutputCatalog::connect(&dsn, "eip", &key).await?;
        let bytes = b"owned output".to_vec();
        let record = receipt(
            "owner",
            "job",
            "source",
            "document_pdf",
            "輸出.pdf",
            "main",
            &bytes,
        );
        let file = publish(
            &db,
            &catalog,
            dir.path(),
            &record,
            "application/pdf",
            &[],
            bytes.clone(),
        )
        .await?;
        assert_eq!(file["id"], record.id);
        // Simulate losing the final catalogue acknowledgement after WebUI committed its row.
        sqlx::query(
            "UPDATE eip.clarification_outputs SET state='unknown',revision=revision+1 WHERE id=$1",
        )
        .bind(&record.id)
        .execute(&db)
        .await?;
        assert_eq!(
            publish(
                &db,
                &catalog,
                dir.path(),
                &record,
                "application/pdf",
                &[],
                bytes.clone()
            )
            .await?,
            file
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM file")
            .fetch_one(&db)
            .await?;
        assert_eq!(count, 1);
        assert_eq!(catalog.receipt("owner", &record.id).await?.state, "stored");
        assert!(
            read_owned(&db, dir.path(), "foreign", &record.id, 100)
                .await
                .is_err()
        );
        let pinned = owned_source(&db, dir.path(), "owner", &record.id, 100)
            .await?
            .pin;
        verify_pin(&db, dir.path(), "owner", &record.id, &pinned).await?;
        // A same-length edit must also invalidate the pin used at the paid model boundary.
        std::fs::write(dir.path().join(&record.id), b"user change!")?;
        assert!(
            verify_pin(&db, dir.path(), "owner", &record.id, &pinned)
                .await
                .is_err()
        );
        std::fs::write(dir.path().join(&record.id), b"changed")?;
        assert!(
            publish(
                &db,
                &catalog,
                dir.path(),
                &record,
                "application/pdf",
                &[],
                bytes
            )
            .await
            .is_err()
        );
        let pending = receipt(
            "owner",
            "another",
            "source",
            "document_pdf",
            "未寫入.pdf",
            "main",
            b"next",
        );
        assert!(catalog.begin_output(&pending).await?.1);
        assert!(
            publish(
                &db,
                &catalog,
                dir.path(),
                &pending,
                "application/pdf",
                &[],
                b"next".to_vec()
            )
            .await
            .is_err()
        );
        assert_eq!(
            catalog.receipt("owner", &pending.id).await?.state,
            "unknown"
        );
        assert!(!dir.path().join(&pending.id).exists());
        Ok(())
    }
}
