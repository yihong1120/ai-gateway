//! Private host ABI for the installed Company Agent Pipe. Browser inputs never
//! supply prompt, billing subject, files, history or model permission decisions.
use crate::*;
use axum::extract::State;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub(crate) struct SocketGuard {
    file: PathBuf,
    _lease: File,
}
impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
    }
}
pub(crate) fn bind(path: &Path) -> Result<(tokio::net::UnixListener, SocketGuard)> {
    ensure!(path.is_absolute(), "Pipe socket path must be absolute");
    let parent = fs::symlink_metadata(path.parent().context("missing socket directory")?)?;
    let uid = unsafe { libc::geteuid() };
    ensure!(
        parent.is_dir() && parent.uid() == uid && parent.mode() & 0o077 == 0,
        "Pipe socket requires a private directory owned by this service"
    );
    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    let lease = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .mode(0o600)
        .open(lock_name)?;
    let meta = lease.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "invalid socket lease"
    );
    fs2::FileExt::try_lock_exclusive(&lease).context("Pipe socket already in use")?;
    if let Ok(md) = fs::symlink_metadata(path) {
        ensure!(
            md.file_type().is_socket() && md.uid() == uid,
            "invalid existing Pipe socket"
        );
        match std::os::unix::net::UnixStream::connect(path) {
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => fs::remove_file(path)?,
            _ => anyhow::bail!("Pipe socket in use"),
        }
    }
    let listener = tokio::net::UnixListener::bind(path)?;
    let guard = SocketGuard {
        file: path.into(),
        _lease: lease,
    };
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok((listener, guard))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Turn {
    pub owner: String,
    pub chat: String,
    pub message: String,
    pub user_message: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Observe {
    pub owner: String,
    pub chat: String,
    pub job: Uuid,
}
fn valid(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= 255
}
const BAD_TURN: Error = Error(422, "找不到目前訊息；請儲存聊天室後重新送出。");
const BAD_ATTACHMENT: Error = Error(422, "請上傳有檔案 ID 的本人附件或 PNG／JPEG 圖片。");
fn is_image(url: &str) -> bool {
    url.starts_with("data:image/png;base64,") || url.starts_with("data:image/jpeg;base64,")
}
pub(super) fn inputs(message: &Value, document: bool) -> Api<(String, Vec<String>, Vec<&str>)> {
    let files = message["files"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut images = Vec::new();
    let instruction = match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let mut text = Vec::new();
            for part in parts {
                match part["type"].as_str() {
                    Some("text") => text.push(part["text"].as_str().unwrap_or("")),
                    Some("image_url") => {
                        let url = part["image_url"]["url"].as_str().unwrap_or("");
                        if is_image(url) {
                            images.push(url)
                        } else if files.is_empty() {
                            return Err(BAD_ATTACHMENT);
                        }
                    }
                    _ => return Err(BAD_TURN),
                }
            }
            text.join("\n")
        }
        _ => return Err(BAD_TURN),
    };
    if (!document && instruction.trim().is_empty()) || instruction.chars().count() > 10_000 {
        return Err(Error(422, "請輸入一萬字以內的工作指令。"));
    }
    let mut ids = Vec::new();
    for item in files {
        if let Some(id) = item["id"].as_str().or_else(|| item["file"]["id"].as_str()) {
            ids.push(Uuid::parse_str(id).map_err(|_| BAD_ATTACHMENT)?.to_string());
        } else if let Some(url) = item["url"].as_str().filter(|s| is_image(s)) {
            images.push(url)
        } else {
            return Err(BAD_ATTACHMENT);
        }
    }
    let mut seen = HashSet::new();
    images.retain(|s| seen.insert(*s));
    if ids.len() + images.len() > (if document { 50 } else { 20 }) {
        return Err(BAD_ATTACHMENT);
    }
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    Ok((instruction, ids, images))
}
fn inline_images(
    raw: Vec<&str>,
    mut files: Vec<Value>,
) -> Api<(Vec<Value>, HashMap<usize, Vec<u8>>)> {
    let mut seen = HashSet::new();
    let mut images = HashMap::new();
    let mut total = files.iter().filter_map(|v| v["size"].as_u64()).sum::<u64>();
    for item in raw {
        if item.len() > 27_000_000 {
            return Err(BAD_ATTACHMENT);
        }
        let (prefix, encoded) = item.split_once(',').ok_or(BAD_ATTACHMENT)?;
        let (ext, sig): (&str, &[u8]) = match prefix {
            "data:image/png;base64" => ("png", b"\x89PNG\r\n\x1a\n"),
            "data:image/jpeg;base64" => ("jpg", b"\xff\xd8\xff"),
            _ => return Err(BAD_ATTACHMENT),
        };
        let bytes = STANDARD.decode(encoded).map_err(|_| BAD_ATTACHMENT)?;
        if !bytes.starts_with(sig) || bytes.len() > files::MAX_BYTES {
            return Err(BAD_ATTACHMENT);
        }
        let hash = digest(&bytes);
        if seen.insert(hash.clone()) {
            let index = files.len();
            total += bytes.len() as u64;
            if total > 50_000_000 {
                return Err(BAD_ATTACHMENT);
            }
            files.push(
                json!({"name":format!("image_{}.{}",index+1,ext),"size":bytes.len(),"hash":hash}),
            );
            images.insert(index, bytes);
        }
    }
    Ok((files, images))
}
async fn submit(State(app): State<App>, Json(v): Json<Turn>) -> Api<Json<Value>> {
    Ok(Json(json!({"job": submit_turn(&app, v).await?})))
}
pub(super) async fn submit_turn(app: &App, v: Turn) -> Api<Uuid> {
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| DB)?
        .as_secs_f64();
    let user = auth::granted(app, auth::saved_user(app, &v.owner).await?).await?;
    let mut tx = app.host.begin().await.map_err(|_| DB)?;
    let (head, messages, current) = saved_turn(&mut tx, &v).await?;
    let (instruction, ids, raw) = inputs(&current, false)?;
    let files:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'path',path,'size',meta::jsonb->'size','hash',meta::jsonb->>'file_hash','name',coalesce(nullif(meta::jsonb->>'name',''),filename)) FROM file WHERE user_id=$1 AND id=ANY($2) AND path IS NOT NULL ORDER BY array_position($2::text[],id)").bind(&v.owner).bind(&ids).fetch_all(&mut *tx).await.map_err(|_|DB)?;
    if files.len() != ids.len() {
        return Err(BAD_ATTACHMENT);
    }
    tx.commit().await.map_err(|_| DB)?;
    let (files, images) = inline_images(raw, files)?;
    let prepared = rooms::Prepared {
        user: head.into(),
        assistant: v.message,
        messages,
        files,
    };
    let job = queue::submit_with_images(
        &app,
        &user,
        &v.chat,
        &prepared,
        &instruction,
        images,
        Some(started),
    )
    .await?;
    Uuid::parse_str(&job).map_err(|_| DB)
}
pub(super) async fn saved_turn(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    v: &Turn,
) -> Api<(String, Vec<Value>, Value)> {
    if [&v.owner, &v.chat, &v.message]
        .into_iter()
        .any(|s| !valid(s))
        || v.user_message.as_deref().is_some_and(|s| !valid(s))
    {
        return Err(BAD_TURN);
    }
    let owned: Option<String> =
        sqlx::query_scalar("SELECT id FROM chat WHERE id=$1 AND user_id=$2 FOR SHARE")
            .bind(&v.chat)
            .bind(&v.owner)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|_| DB)?;
    owned.ok_or(MISSING)?;
    let reply: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT role,parent_id FROM chat_message WHERE chat_id=$1 AND id=$1||'-'||$2",
    )
    .bind(&v.chat)
    .bind(&v.message)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|_| DB)?;
    let parent = reply.as_ref().and_then(|r| r.1.as_deref());
    let head = v.user_message.as_deref().or(parent).ok_or(BAD_TURN)?;
    if reply
        .as_ref()
        .is_some_and(|r| r.0 != "assistant" || parent != Some(head))
    {
        return Err(BAD_TURN);
    }
    let mut messages = rooms::branch(tx, &v.chat, Some(head)).await?;
    let current = messages
        .pop()
        .filter(|m| m["id"] == head && m["role"] == "user")
        .ok_or(BAD_TURN)?;
    if messages.is_empty() && current["parentId"].is_string() {
        return Err(BAD_TURN);
    }
    Ok((head.to_owned(), messages, current))
}
async fn observe(State(app): State<App>, Json(v): Json<Observe>) -> Api<Json<Value>> {
    let content = observe_turn(&app, &v, false).await?;
    Ok(Json(
        json!({"done":content.done,"description":content.description,"content":content.body}),
    ))
}
pub(super) async fn observe_turn(
    app: &App,
    v: &Observe,
    document: bool,
) -> Api<company_agent::chat_render::Content> {
    let user = auth::saved_user(&app, &v.owner).await?;
    let id = v.job.to_string();
    let (kind, subject) = if document {
        ("document", format!("document:{}", user.id))
    } else {
        ("company", user.subject.clone())
    };
    let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM web_jobs WHERE id=$1 AND owner=$2 AND subject=$3 AND chat=$4 AND kind=$5)").bind(&id).bind(&user.id).bind(&subject).bind(&v.chat).bind(kind).fetch_one(&app.agent).await.map_err(|_|DB)?;
    let owned: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM chat WHERE id=$1 AND user_id=$2)")
            .bind(&v.chat)
            .bind(&user.id)
            .fetch_one(&app.host)
            .await
            .map_err(|_| DB)?;
    if !allowed || !owned {
        return Err(MISSING);
    }
    let mut job = company_agent::queue_view::jobs(&app.agent, &user.id, Some(&id))
        .await
        .map_err(|_| DB)?
        .pop()
        .ok_or(MISSING)?;
    if document && job["groups"].is_array() {
        let files = job["files"].as_array_mut().ok_or(DB)?;
        let ids: Vec<_> = files.iter().filter_map(|f| f["id"].as_str()).collect();
        let stored: Vec<String> = sqlx::query_scalar("SELECT id FROM clarification_outputs WHERE owner=$1 AND job_id=$2 AND id=ANY($3) AND state='stored'")
            .bind(&v.owner).bind(&id).bind(&ids).fetch_all(&app.eip).await.map_err(|_|DB)?;
        let visible: Vec<String> =
            sqlx::query_scalar("SELECT id FROM file WHERE user_id=$1 AND id=ANY($2)")
                .bind(&v.owner)
                .bind(stored)
                .fetch_all(&app.host)
                .await
                .map_err(|_| DB)?;
        files.retain(|f| {
            f["id"]
                .as_str()
                .is_some_and(|id| visible.iter().any(|v| v == id))
        });
        company_agent::queue_view::render_document(&mut job).map_err(|_| DB)?;
    }
    company_agent::chat_render::Content::from_job(&job).map_err(|_| DB)
}
pub(crate) fn router(app: App) -> Router {
    let routes = Router::new()
        .route("/submit", post(submit))
        .route("/observe", post(observe));
    let routes = if app.usage_functions.is_some() {
        routes.merge(usage_functions::routes())
    } else {
        routes
    };
    routes.layer(DefaultBodyLimit::max(16_384)).with_state(app)
}
