//! Owner-scoped file registration for unattended local WebUI storage.
use super::*;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub(crate) fn root() -> Result<PathBuf> {
    if std::env::var_os("STORAGE_PROVIDER").is_some_and(|v| v != "local") {
        return Err(Error(503, "背景交付需要 WebUI 的本機檔案儲存。".into()));
    }
    let data = std::env::var_os("DATA_DIR").ok_or_else(Error::host)?;
    let path = Path::new(&data).join("uploads");
    if !path.is_absolute() || !path.symlink_metadata()?.is_dir() {
        return Err(Error::host());
    }
    Ok(path.canonicalize()?)
}

pub(super) async fn store(
    app: &App,
    output: &Delivery<'_>,
    receipt: &OutputReceipt,
    bytes: Vec<u8>,
) -> Result<()> {
    let root = root()?;
    let path = root.join(&receipt.id);
    let mut meta = json!({"name":receipt.name,"content_type":output.mime,"size":receipt.size,"file_hash":receipt.sha256,
        "data":{"generated_by":"official_document_processor_pipe","kind":output.kind,"source_file_id":output.source,"output_job_id":output.job}});
    if output.kind == "calendar_csv" {
        meta["calendar_csv_format"] = json!("netask-urlencoded-v1");
    }
    if !output.sources.is_empty() {
        meta["eip_group_source_ids"] = json!(output.sources);
    }
    // Reserve the owner and public ID before placing the bytes on disk.
    // WebUI readers only see the registration once the durable write has completed.
    let pool = app.webui.as_ref().ok_or_else(Error::host)?;
    let mut tx = pool.begin().await.map_err(|_| Error::host())?;
    sqlx::query("INSERT INTO file(id,user_id,filename,path,data,meta,created_at,updated_at) VALUES($1,$2,$3,$4,'{}',$5,$6,$6)")
        .bind(&receipt.id).bind(output.owner).bind(output.name).bind(path.to_str().ok_or_else(Error::host)?)
        .bind(meta).bind(now() as i64).execute(&mut *tx).await.map_err(|_|Error::host())?;
    let destination = path.clone();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(&root)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(destination)?;
        File::open(root)?.sync_all()
    })
    .await
    .map_err(|_| Error::host())??;
    tx.commit().await.map_err(|_| Error::host())?;
    Ok(())
}

pub(crate) async fn read(app: &App, owner: &str, id: &str) -> Result<(Value, Vec<u8>)> {
    Uuid::parse_str(id).map_err(|_| Error::host())?;
    let path = root()?.join(id);
    let row: (String, Value) = sqlx::query_as(
        "SELECT filename, meta::jsonb FROM file WHERE user_id=$1 AND id=$2 AND path=$3",
    )
    .bind(owner)
    .bind(id)
    .bind(path.to_str().ok_or_else(Error::host)?)
    .fetch_one(app.webui.as_ref().ok_or_else(Error::host)?)
    .await
    .map_err(|_| Error::host())?;
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let metadata = f.metadata()?;
        if !metadata.is_file() || metadata.len() > LIMIT as u64 {
            return Err(Error::host());
        }
        let mut bytes = Vec::new();
        f.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > LIMIT {
            return Err(Error::host());
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| Error::host())??;
    Ok((
        json!({"id":id,"user_id":owner,"filename":row.0,"meta":row.1}),
        bytes,
    ))
}
