use super::*;
use crate::auth::Owner;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use serde::Deserialize;
use sqlx::{Postgres, Transaction};
use std::collections::HashSet;

pub(super) type Tx<'a> = Transaction<'a, Postgres>;
#[derive(Deserialize)]
pub(super) struct Page {
    offset: Option<i64>,
    limit: Option<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct New {
    #[serde(default = "default_title")]
    title: String,
}
fn default_title() -> String {
    DEFAULT_TITLE.to_owned()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Turn {
    request_id: Uuid,
    content: String,
    #[serde(default)]
    attachment_ids: Vec<Uuid>,
}
pub(super) struct Prepared {
    pub user: String,
    pub assistant: String,
    pub messages: Vec<Value>,
    pub files: Vec<Value>,
}
const ROOM: &str = "SELECT jsonb_build_object('id',id,'title',title,'created_at',created_at,'updated_at',updated_at) FROM chat WHERE user_id=$1 AND meta::jsonb->'visionnaire_company_agent'='true'::jsonb AND archived IS FALSE";
pub(super) async fn require(app: &App, owner: &str, id: &str) -> Api<Value> {
    sqlx::query_scalar(&format!("{ROOM} AND id=$2"))
        .bind(owner)
        .bind(id)
        .fetch_optional(&app.host)
        .await
        .map_err(|_| DB)?
        .ok_or(MISSING)
}
pub(super) async fn list(
    State(app): State<App>,
    h: HeaderMap,
    Query(p): Query<Page>,
) -> Api<Json<Value>> {
    let u = auth::owner(&app, &h).await?;
    let (offset, limit) = (p.offset.unwrap_or(0), p.limit.unwrap_or(50));
    if offset < 0 || !(1..=100).contains(&limit) {
        return Err(INVALID);
    }
    let rows: Vec<Value> = sqlx::query_scalar(&format!(
        "{ROOM} ORDER BY updated_at DESC,id OFFSET $2 LIMIT $3"
    ))
    .bind(&u.id)
    .bind(offset)
    .bind(limit)
    .fetch_all(&app.host)
    .await
    .map_err(|_| DB)?;
    Ok(Json(json!({"chats":rows})))
}
pub(super) async fn create(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<New>,
) -> Api<(StatusCode, Json<Value>)> {
    let u = auth::writer(&app, &h).await?;
    if v.title.is_empty() || v.title.contains('\0') || v.title.chars().count() > 120 {
        return Err(INVALID);
    }
    let title = if v.title.trim().is_empty() {
        DEFAULT_TITLE
    } else {
        v.title.trim()
    };
    let id = Uuid::new_v4().to_string();
    let at = now();
    sqlx::query("INSERT INTO chat(id,user_id,title,chat,meta,archived,pinned,created_at,updated_at) VALUES($1,$2,$3,$4,$5,false,false,$6,$6)")
        .bind(&id).bind(&u.id).bind(title).bind(json!({"title":title,"models":[MODEL]})).bind(json!({"visionnaire_company_agent":true})).bind(at).execute(&app.host).await.map_err(|_|DB)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"id":id,"title":title,"created_at":at,"updated_at":at})),
    ))
}
pub(super) async fn branch(tx: &mut Tx<'_>, room: &str, head: Option<&str>) -> Api<Vec<Value>> {
    let Some(head) = head else { return Ok(vec![]) };
    let rows: Vec<Value> = sqlx::query_scalar(include_str!("branch.sql"))
        .bind(room)
        .bind(head)
        .fetch_all(&mut **tx)
        .await
        .map_err(|_| DB)?;
    Ok(rows)
}
fn attachment_ids(message: &Value) -> Vec<&str> {
    message["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["id"].as_str())
        .collect()
}
fn public(m: &Value) -> Value {
    let role = m["role"].as_str().unwrap_or("");
    json!({"id":m["id"],"parent_id":m["parentId"],"role":role,"content":m.get("visionnaire_content").unwrap_or(&m["content"]),
        "done":m["done"].as_bool().unwrap_or(role=="user"),"created_at":m["timestamp"],"attachment_ids":attachment_ids(m),
        "request_id":m["visionnaire_request_id"],"job_id":m["company_agent_job_id"],"error":if m["company_agent_job_id"].is_null(){m["visionnaire_dispatch_error"].clone()}else{Value::Null}})
}
pub(super) async fn detail(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<Uuid>,
) -> Api<Json<Value>> {
    let u = auth::owner(&app, &h).await?;
    let id = id.to_string();
    let mut result = require(&app, &u.id, &id).await?;
    let mut tx = app.host.begin().await.map_err(|_| DB)?;
    let head:Option<String>=sqlx::query_scalar("SELECT current_message_id FROM chat WHERE id=$1 AND user_id=$2 AND archived IS FALSE AND meta::jsonb->'visionnaire_company_agent'='true'::jsonb FOR SHARE").bind(&id).bind(&u.id).fetch_optional(&mut *tx).await.map_err(|_|DB)?.ok_or(MISSING)?;
    let mut messages: Vec<Value> = branch(&mut tx, &id, head.as_deref())
        .await?
        .iter()
        .filter(|m| m["role"] == "user" || m["role"] == "assistant")
        .map(public)
        .collect();
    tx.commit().await.map_err(|_| DB)?;
    let ids: Vec<String> = messages
        .iter()
        .filter(|m| m["role"] == "assistant")
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .collect();
    if !ids.is_empty() {
        let jobs = jobs::by_turn(&app, &u, &id, &ids).await?;
        for m in messages.iter_mut().filter(|m| m["role"] == "assistant") {
            m["job_id"] = json!(jobs.get(m["id"].as_str().unwrap_or("")));
        }
    }
    result["messages"] = json!(messages);
    Ok(Json(result))
}
async fn prepare(app: &App, u: &Owner, room: Uuid, v: &Turn) -> Api<Prepared> {
    let user = Uuid::new_v5(&room, format!("user/{}", v.request_id).as_bytes()).to_string();
    let assistant =
        Uuid::new_v5(&room, format!("assistant/{}", v.request_id).as_bytes()).to_string();
    let room = room.to_string();
    let at = now();
    let mut tx = app.host.begin().await.map_err(|_| DB)?;
    let (head,title):(Option<String>,String)=sqlx::query_as("SELECT current_message_id,title FROM chat WHERE id=$1 AND user_id=$2 AND archived IS FALSE AND meta::jsonb->'visionnaire_company_agent'='true'::jsonb FOR UPDATE").bind(&room).bind(&u.id).fetch_optional(&mut *tx).await.map_err(|_|DB)?.ok_or(MISSING)?;
    let mut history = branch(&mut tx, &room, head.as_deref()).await?;
    let existed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_message WHERE chat_id=$1 AND id=ANY($2))",
    )
    .bind(&room)
    .bind([format!("{room}-{user}"), format!("{room}-{assistant}")].as_slice())
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| DB)?;
    let ids: Vec<String> = v.attachment_ids.iter().map(ToString::to_string).collect();
    if existed {
        // An idempotent retry can address a prior branch after subsequent turns.
        history = branch(&mut tx, &room, Some(&assistant)).await?;
        let prior = history.iter().rev().nth(1);
        let reply = history.last();
        let matching = prior.zip(reply).is_some_and(|(a, b)| {
            a["id"] == user
                && b["id"] == assistant
                && a["role"] == "user"
                && b["role"] == "assistant"
                && b["parentId"] == user
                && a["visionnaire_request_id"] == v.request_id.to_string()
                && b["visionnaire_request_id"] == v.request_id.to_string()
                && a["content"] == v.content
                && attachment_ids(a) == ids
        });
        if !matching {
            return Err(Error(409, "此請求識別碼已用於其他訊息內容。"));
        }
        if reply.is_some_and(|m| {
            !m["visionnaire_dispatch_error"].is_null() && m["company_agent_job_id"].is_null()
        }) {
            if head.as_deref() != Some(assistant.as_str()) {
                return Err(Error(409, "這則送件失敗後已有新訊息，請另送新訊息。"));
            }
            sqlx::query("UPDATE chat_message SET done=false,data=coalesce(data::jsonb,'{}')-'visionnaire_dispatch_error',updated_at=$2 WHERE id=$1").bind(format!("{room}-{assistant}")).bind(at).execute(&mut *tx).await.map_err(|_|DB)?;
        }
        history.truncate(history.len() - 2);
    } else {
        if head.is_some()
            && history
                .last()
                .is_none_or(|m| m["role"] != "assistant" || m["done"] == false)
        {
            return Err(Error(409, "上一則回覆尚未完成，請稍後再傳送。"));
        }
    }
    let sources = if existed {
        vec![]
    } else {
        files::owned(&mut tx, &u.id, &room, &ids).await?
    };
    if !existed {
        let file_refs: Vec<Value> = sources
            .iter()
            .map(|f| json!({"type":"file","id":f["id"],"name":f["name"]}))
            .collect();
        for (id, role, parent, content, model, attachments, done, data) in [
            (
                &user,
                "user",
                head.as_deref(),
                v.content.as_str(),
                None,
                json!(file_refs),
                None,
                json!({"visionnaire_request_id":v.request_id,"childrenIds":[assistant],"models":[MODEL]}),
            ),
            (
                &assistant,
                "assistant",
                Some(user.as_str()),
                "",
                Some(MODEL),
                Value::Null,
                Some(false),
                json!({"visionnaire_request_id":v.request_id,"childrenIds":[]}),
            ),
        ] {
            sqlx::query("INSERT INTO chat_message(id,chat_id,user_id,role,parent_id,content,model_id,files,done,data,created_at,updated_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$11)").bind(format!("{room}-{id}")).bind(&room).bind(&u.id).bind(role).bind(parent).bind(json!(content)).bind(model).bind(attachments).bind(done).bind(data).bind(at).execute(&mut *tx).await.map_err(|_|DB)?;
        }
        if let Some(parent) = &head {
            sqlx::query("UPDATE chat_message SET data=jsonb_set(coalesce(data::jsonb,'{}'),'{childrenIds}',coalesce(data::jsonb->'childrenIds','[]') || to_jsonb($2::text)),updated_at=$3 WHERE id=$1").bind(format!("{room}-{parent}")).bind(&user).bind(at).execute(&mut *tx).await.map_err(|_|DB)?;
        }
        let title = if head.is_none() && title == DEFAULT_TITLE {
            v.content
                .trim()
                .lines()
                .next()
                .unwrap_or(DEFAULT_TITLE)
                .chars()
                .take(64)
                .collect()
        } else {
            title
        };
        sqlx::query("UPDATE chat SET current_message_id=$2,updated_at=$3,title=$4,chat=jsonb_set(coalesce(chat::jsonb,'{}'),'{title}',to_jsonb($4::text)) WHERE id=$1").bind(&room).bind(&assistant).bind(at).bind(title).execute(&mut *tx).await.map_err(|_|DB)?;
    }
    tx.commit().await.map_err(|_| DB)?;
    Ok(Prepared {
        user,
        assistant,
        files: sources,
        messages: history,
    })
}
pub(super) async fn send(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<Uuid>,
    Json(v): Json<Turn>,
) -> Api<(StatusCode, Json<Value>)> {
    let u = auth::writer(&app, &h).await?;
    if v.content.trim().is_empty()
        || v.content.chars().count() > 10000
        || v.content.contains('\0')
        || v.attachment_ids.len() > 20
        || v.attachment_ids.iter().collect::<HashSet<_>>().len() != v.attachment_ids.len()
    {
        return Err(INVALID);
    }
    let room = id.to_string();
    let mut prepared = prepare(&app, &u, id, &v).await?;
    let mut known =
        jobs::by_turn(&app, &u, &room, std::slice::from_ref(&prepared.assistant)).await?;
    let key = if let Some(id) = known.remove(&prepared.assistant) {
        id
    } else {
        if !v.attachment_ids.is_empty() && prepared.files.is_empty() {
            let ids: Vec<String> = v.attachment_ids.iter().map(ToString::to_string).collect();
            let mut tx = app.host.begin().await.map_err(|_| DB)?;
            prepared.files = files::owned(&mut tx, &u.id, &room, &ids).await?;
            tx.commit().await.map_err(|_| DB)?;
        }
        match queue::submit(&app, &u, &room, &prepared, &v.content).await {
            Ok(key) => key,
            Err(error) => {
                if error.0 < 500 {
                    sqlx::query("UPDATE chat_message m SET done=true,data=coalesce(m.data::jsonb,'{}')||jsonb_build_object('visionnaire_dispatch_error',$5::text),updated_at=$6 FROM chat c WHERE c.id=$1 AND c.user_id=$2 AND c.current_message_id=$3 AND m.id=$4 AND m.role='assistant' AND m.data::jsonb->>'company_agent_job_id' IS NULL AND m.content::jsonb=to_jsonb(''::text)").bind(&room).bind(&u.id).bind(&prepared.assistant).bind(format!("{room}-{}",prepared.assistant)).bind(error.1).bind(now()).execute(&app.host).await.map_err(|_|DB)?;
                }
                return Err(error);
            }
        }
    };
    Ok((
        StatusCode::ACCEPTED,
        Json(
            json!({"chat_id":room,"user_message_id":prepared.user,"assistant_message_id":prepared.assistant,"job_id":key}),
        ),
    ))
}
