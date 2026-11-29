use super::*;
use crate::auth::Owner;
use axum::{
    extract::{Path, State},
    http::HeaderMap,
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use std::collections::HashMap;

const GONE: Error = Error(404, "找不到這筆聊天工作或成果。");
pub(super) async fn by_turn(
    app: &App,
    u: &Owner,
    room: &str,
    ids: &[String],
) -> Api<HashMap<String, String>> {
    let rows:Vec<(String,String,Vec<String>)>=sqlx::query_as("SELECT id,request_id,request_aliases FROM web_jobs WHERE kind='company' AND owner=$1 AND subject=$2 AND chat=$3 AND (request_id=ANY($4) OR request_aliases && $4::text[])").bind(&u.id).bind(&u.subject).bind(room).bind(ids).fetch_all(&app.agent).await.map_err(|_|DB)?;
    let mut jobs = HashMap::new();
    for (id, request, aliases) in rows {
        for message in std::iter::once(request).chain(aliases) {
            jobs.insert(message, id.clone());
        }
    }
    Ok(jobs)
}
async fn access(app: &App, h: &HeaderMap, id: &str, artifact: bool) -> Api<Owner> {
    let u = auth::owner(app, h).await?;
    let sql = if artifact {
        "SELECT w.chat FROM artifacts a JOIN web_jobs w ON w.engine_job=a.job AND w.owner=a.owner WHERE a.id=$1 AND w.owner=$2 AND w.subject=$3 AND w.kind='company'"
    } else {
        "SELECT chat FROM web_jobs WHERE id=$1 AND owner=$2 AND subject=$3 AND kind='company'"
    };
    let room: String = sqlx::query_scalar(sql)
        .bind(id)
        .bind(&u.id)
        .bind(&u.subject)
        .fetch_optional(&app.agent)
        .await
        .map_err(|_| DB)?
        .ok_or(GONE)?;
    rooms::require(app, &u.id, &room).await?;
    Ok(u)
}
async fn result(app: &App, u: &Owner, id: &str) -> Api<Json<Value>> {
    let mut result = company_agent::queue_view::jobs(&app.agent, &u.id, Some(id))
        .await
        .map_err(|_| DB)?
        .pop()
        .ok_or(GONE)?;
    let mut public = json!({});
    for key in ["id", "status", "progress", "answer", "error", "notices"] {
        if let Some(value) = result.get_mut(key) {
            public[key] = value.take();
        }
    }
    let files:Vec<Value>=result["files"].as_array().ok_or(DB)?.iter().map(|f|json!({"id":f["id"],"name":f["name"],"url":format!("/bff/chat/v1/artifacts/{}",f["id"].as_str().unwrap_or(""))})).collect();
    public["files"] = json!(files);
    Ok(Json(public))
}
pub(super) async fn get(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<Uuid>,
) -> Api<Json<Value>> {
    let id = id.to_string();
    let u = access(&app, &h, &id, false).await?;
    result(&app, &u, &id).await
}
pub(super) async fn cancel(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<Uuid>,
) -> Api<Json<Value>> {
    let id = id.to_string();
    let u = access(&app, &h, &id, false).await?;
    sqlx::query("UPDATE web_jobs SET cancel_requested=true,status=CASE WHEN status='queued' THEN 'cancelled' ELSE status END,progress=CASE WHEN status='queued' THEN '已取消' ELSE '正在取消；已產生的成果保留' END WHERE id=$1 AND owner=$2 AND subject=$3 AND status IN ('queued','running')").bind(&id).bind(&u.id).bind(&u.subject).execute(&app.agent).await.map_err(|_|DB)?;
    result(&app, &u, &id).await
}
pub(super) async fn artifact(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<Uuid>,
) -> Api<Response> {
    let id = id.to_string();
    let u = access(&app, &h, &id, true).await?;
    let (name, sha, data): (String, String, Vec<u8>) =
        sqlx::query_as("SELECT name,sha,data FROM artifacts WHERE id=$1 AND owner=$2")
            .bind(&id)
            .bind(&u.id)
            .fetch_optional(&app.agent)
            .await
            .map_err(|_| DB)?
            .ok_or(GONE)?;
    if digest(&data) != sha {
        return Err(DB);
    }
    let disposition = format!(
        "attachment; filename*=UTF-8''{}",
        utf8_percent_encode(&name, NON_ALPHANUMERIC)
    );
    Ok((
        [
            ("content-type", "application/octet-stream".to_owned()),
            ("content-disposition", disposition),
            ("etag", format!("\"{sha}\"")),
        ],
        data,
    )
        .into_response())
}
