use super::*;
use crate::rooms::Tx;
use axum::extract::{Multipart, Path as RoutePath, State};
use axum::http::HeaderMap;

pub(super) use company_agent::source_snapshots::MAX_BYTES;
use company_agent::source_snapshots::name_ok;
pub(super) use company_agent::source_snapshots::{Snapshot, namespace};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
};
impl From<company_agent::source_snapshots::Error> for Error {
    fn from(e: company_agent::source_snapshots::Error) -> Self {
        Self(e.0, e.1)
    }
}
pub(super) async fn upload(
    State(app): State<App>,
    h: HeaderMap,
    RoutePath(room): RoutePath<Uuid>,
    multipart: Result<Multipart, axum::extract::multipart::MultipartRejection>,
) -> Api<(StatusCode, Json<Value>)> {
    let u = auth::writer(&app, &h).await?;
    let room = room.to_string();
    rooms::require(&app, &u.id, &room).await?;
    let mut form =
        multipart.map_err(|_| Error(415, "請使用 multipart/form-data 上傳單一附件。"))?;
    let invalid = || Error(400, "請使用 file 欄位上傳一個檔案。");
    let mut field = form
        .next_field()
        .await
        .map_err(|_| invalid())?
        .ok_or_else(invalid)?;
    if field.name() != Some("file") {
        return Err(invalid());
    }
    let name = field.file_name().ok_or(INVALID)?.to_owned();
    if !name_ok(&name) {
        return Err(Error(422, "不支援的附件名稱或格式。"));
    }
    let content_type = field
        .content_type()
        .unwrap_or("application/octet-stream")
        .to_owned();
    let mut data = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Error(413, "附件超過 20 MB。")
        } else {
            invalid()
        }
    })? {
        if data.len() + chunk.len() > MAX_BYTES {
            return Err(Error(413, "附件超過 20 MB。"));
        }
        data.extend_from_slice(&chunk);
    }
    drop(field);
    if data.is_empty() {
        return Err(Error(422, "請上傳一個有名稱且非空白的附件。"));
    }
    if form.next_field().await.map_err(|_| invalid())?.is_some() {
        return Err(invalid());
    }
    let id = Uuid::new_v4().to_string();
    let size = data.len();
    let root = app.uploads.clone();
    let mut filename = format!("{id}_{}", name);
    if filename.len() > 255 {
        filename = format!(
            "{id}.{}",
            name.rsplit_once('.').unwrap().1.to_ascii_lowercase()
        );
    }
    let file_hash = digest(&data);
    let limit = if flag("ENABLE_PERSISTENT_CONFIG", true) {
        let saved: Option<Value> =
            sqlx::query_scalar("SELECT value FROM config WHERE key='rag.file.max_size'")
                .fetch_optional(&app.host)
                .await
                .map_err(|_| DB)?;
        saved.map(|v| v.as_u64().unwrap_or(0))
    } else {
        None
    }
    .unwrap_or_else(|| opt("RAG_FILE_MAX_SIZE", "0").parse().unwrap_or(0));
    if limit > 0 && (size as u64) > limit.saturating_mul(1024 * 1024) {
        return Err(Error(413, "附件超過上傳大小限制。"));
    }
    let location = if let Some(cloud) = &app.cloud {
        cloud.upload(&app, &id, &u.id, &filename, data).await?
    } else {
        let path = tokio::task::spawn_blocking(move || -> std::io::Result<PathBuf> {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&root)?;
            if !fs::symlink_metadata(&root)?.is_dir() {
                return Err(std::io::Error::other("invalid upload directory"));
            }
            let dest = root.join(filename);
            let mut out = OpenOptions::new()
                .mode(0o600)
                .write(true)
                .create_new(true)
                .open(&dest)?;
            if let Err(e) = out
                .write_all(&data)
                .and_then(|_| out.sync_all())
                .and_then(|_| File::open(root)?.sync_all())
            {
                let _ = fs::remove_file(&dest);
                return Err(e);
            }
            Ok(dest)
        })
        .await
        .map_err(|_| DB)?
        .map_err(|_| DB)?;
        path.to_string_lossy().into_owned()
    };
    let res=sqlx::query("INSERT INTO file(id,user_id,filename,path,data,meta,created_at,updated_at) VALUES($1,$2,$3,$4,$5,$6,$7,$7)")
        .bind(&id).bind(&u.id).bind(&name).bind(&location).bind(json!({})).bind(json!({"name":name,"size":size,"content_type":content_type,"file_hash":file_hash,"data":{"visionnaire_chat_id":room}})).bind(now()).execute(&app.host).await;
    if res.is_err() {
        // A lost PostgreSQL acknowledgement can still have committed the file row.
        if let Ok(false) =
            sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM file WHERE id=$1)")
                .bind(&id)
                .fetch_one(&app.host)
                .await
        {
            if let Some(cloud) = &app.cloud {
                cloud.discard(&location, &id).await;
            } else {
                let _ = tokio::fs::remove_file(&location).await;
            }
        }
        return Err(DB);
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({"id":id,"name":name,"size":size})),
    ))
}
pub(super) async fn owned(
    tx: &mut Tx<'_>,
    owner: &str,
    room: &str,
    ids: &[String],
) -> Api<Vec<Value>> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'path',path,'size',meta::jsonb->'size','hash',meta::jsonb->>'file_hash','name',coalesce(nullif(meta::jsonb->>'name',''),filename)) FROM file WHERE user_id=$1 AND id=ANY($2) AND path IS NOT NULL AND path<>'' AND meta::jsonb #>> '{data,visionnaire_chat_id}'=$3 ORDER BY array_position($2::text[],id)").bind(owner).bind(ids).bind(room).fetch_all(&mut **tx).await.map_err(|_|DB)?;
    if rows.len() != ids.len() {
        return Err(Error(404, "附件不存在或不屬於此聊天室。"));
    }
    let mut total = 0;
    for row in &rows {
        let n = row["size"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= MAX_BYTES as u64)
            .ok_or(Error(413, "附件不可為空，且單檔須在 20 MB 以內。"))?;
        if !row["name"].as_str().is_some_and(name_ok) {
            return Err(INVALID);
        }
        total += n;
    }
    if total > 50_000_000 {
        return Err(Error(413, "本次訊息的附件合計超過 50 MB。"));
    }
    Ok(rows)
}
