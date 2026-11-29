//! Only the signed-in human's same-origin browser session can change a resource grant or start paid work.
use super::{operations, store, Authority, Error};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

type Reply = Result<Response, (StatusCode, Json<Value>)>;
fn fail(status: u16, message: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::from_u16(status).unwrap(),
        Json(json!({"detail":message})),
    )
}
fn policy(e: Error) -> (StatusCode, Json<Value>) {
    match e {
        Error::Denied(code, message) => (
            StatusCode::CONFLICT,
            Json(json!({"detail":{"code":code,"message":message}})),
        ),
        Error::Authentication => fail(403, "需要本人啟用的 OIDC 帳號。"),
        _ => fail(503, "公司資源暫時無法使用。"),
    }
}
async fn user(
    s: &Authority,
    headers: &HeaderMap,
    write: bool,
) -> Result<(String, String), (StatusCode, Json<Value>)> {
    if write
        && (headers.contains_key(header::AUTHORIZATION)
            || headers.get_all(header::ORIGIN).iter().count() != 1
            || headers
                .get(header::ORIGIN)
                .is_none_or(|v| v.as_bytes() != s.cfg.origin.as_bytes())
            || headers.get_all("x-company-action").iter().count() != 1
            || headers
                .get("x-company-action")
                .is_none_or(|v| v.as_bytes() != b"1"))
    {
        return Err(fail(403, "請從本站工作頁使用本人登入狀態確認操作。"));
    }
    if !headers.contains_key(header::COOKIE) && !headers.contains_key(header::AUTHORIZATION) {
        return Err(fail(401, "請先登入。"));
    }
    let mut request = s.http.get(
        s.webui_origin
            .join("/api/v1/auths/")
            .map_err(|_| fail(503, "WebUI 未配置。"))?,
    );
    for key in [header::COOKIE, header::AUTHORIZATION] {
        if headers.get_all(&key).iter().count() > 1 {
            return Err(fail(401, "登入身分不明確。"));
        }
        if let Some(value) = headers.get(&key) {
            request = request.header(key, value);
        }
    }
    let mut res = request
        .send()
        .await
        .map_err(|_| fail(503, "暫時無法驗證帳號。"))?;
    if matches!(res.status().as_u16(), 401 | 403) {
        return Err(fail(401, "請先登入。"));
    }
    if !res.status().is_success() {
        return Err(fail(503, "暫時無法驗證帳號。"));
    }
    let mut bytes = vec![];
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|_| fail(503, "暫時無法驗證帳號。"))?
    {
        if bytes.len() + chunk.len() > 512 * 1024 {
            return Err(fail(503, "無法解析帳號。"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let person: Value = serde_json::from_slice(&bytes).map_err(|_| fail(503, "無法解析帳號。"))?;
    if !matches!(person["role"].as_str(), Some("user" | "admin")) {
        return Err(fail(403, "需要已啟用的本人帳號。"));
    }
    let owner = person["id"]
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 255)
        .ok_or_else(|| fail(403, "需要已啟用的本人帳號。"))?;
    let subject:Option<String>=sqlx::query_scalar("SELECT oauth::jsonb #>> '{oidc,sub}' FROM \"user\" WHERE id=$1 AND role IN('admin','user')").bind(owner).fetch_optional(&s.webui).await.map_err(|_|fail(503,"暫時無法驗證帳號。"))?.flatten();
    let subject = subject
        .filter(|s| !s.is_empty() && s.trim() == s && s.chars().count() <= 255)
        .ok_or_else(|| fail(403, "請先使用公司 OIDC 帳號登入。"))?;
    Ok((owner.into(), subject))
}

async fn status(State(s): State<Arc<Authority>>, headers: HeaderMap) -> Reply {
    let (owner, _) = user(&s, &headers, false).await?;
    let rows:Vec<(String,bool)>=sqlx::query_as("SELECT client,enabled AND updated+30*86400>extract(epoch from now()) FROM mcp_grants WHERE owner=$1").bind(owner).fetch_all(&s.db).await.map_err(|_|policy(Error::Unavailable))?;
    let clients=s.cfg.clients.iter().map(|client|json!({"client_id":client,"enabled":rows.iter().find(|(c,_)|c==client).is_none_or(|(_,v)|*v)})).collect::<Vec<_>>();
    Ok(
        Json(json!({"enabled":true,"resource_mode":"all_owned_bindings","clients":clients}))
            .into_response(),
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    client_id: String,
    enabled: bool,
}
async fn access(State(s): State<Arc<Authority>>, headers: HeaderMap, body: Bytes) -> Reply {
    let (owner, _) = user(&s, &headers, true).await?;
    let args: Update =
        serde_json::from_slice(&body).map_err(|_| fail(422, "請選擇有效的公司工具及存取狀態。"))?;
    if !s.cfg.clients.contains(&args.client_id) {
        return Err(fail(422, "請選擇有效的公司工具及存取狀態。"));
    }
    let mut tx = s.db.begin().await.map_err(|_| policy(Error::Unavailable))?;
    store::lock(&mut tx, &s.schema).await.map_err(policy)?;
    sqlx::query("INSERT INTO mcp_grants(owner,client,enabled,revision,updated) VALUES($1,$2,$3,$4,extract(epoch from now())) ON CONFLICT(owner,client) DO UPDATE SET enabled=excluded.enabled,revision=excluded.revision,updated=excluded.updated")
        .bind(owner).bind(args.client_id).bind(args.enabled).bind(uuid::Uuid::new_v4().simple().to_string()).execute(&mut *tx).await.map_err(|_|policy(Error::Unavailable))?;
    tx.commit().await.map_err(|_| policy(Error::Unavailable))?;
    Ok(Json(json!({"updated":true})).into_response())
}
fn identifier(id: &str) -> Result<(), (StatusCode, Json<Value>)> {
    if id.len() != 32
        || !id
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
    {
        return Err(fail(404, "操作不存在。"));
    }
    Ok(())
}
async fn detail(
    State(s): State<Arc<Authority>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply {
    let (owner, _) = user(&s, &headers, false).await?;
    identifier(&id)?;
    let mut db =
        s.db.acquire()
            .await
            .map_err(|_| policy(Error::Unavailable))?;
    let op = operations::load(&mut db, &owner, &id)
        .await
        .map_err(|e| match e {
            Error::Denied(_, _) => fail(404, "操作不存在或沒有權限。"),
            _ => policy(e),
        })?;
    let handles = op.payload["handles"]
        .as_array()
        .ok_or_else(|| policy(Error::Unavailable))?;
    Ok(Json(json!({"operation":id,"client_id":op.client,"instruction":op.payload["instruction"],"attachments":handles.len(),"model_profile":op.payload["model_profile"],"status":if op.job.is_some(){"submitted"}else{"awaiting_personal_confirmation"},"notice":"確認後會使用本人既有模型額度；相同文件與判讀條件沿用持久分析。尚未寫入行事曆。"})).into_response())
}
async fn start(
    State(s): State<Arc<Authority>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let (owner, subject) = user(&s, &headers, true).await?;
    identifier(&id)?;
    if serde_json::from_slice::<Value>(&body).ok() != Some(json!({"confirm":true})) {
        return Err(fail(422, "請本人確認此分析。"));
    }
    let job = operations::submit(&s, &owner, &subject, &id)
        .await
        .map_err(policy)?;
    Ok(Json(json!({"job":job,"status":"submitted","workspace_url":"/agents"})).into_response())
}
async fn page(State(s): State<Arc<Authority>>, headers: HeaderMap, uri: axum::http::Uri) -> Reply {
    user(&s, &headers, false).await?;
    let mut res = if uri.path().ends_with(".js") {
        (
            [(header::CONTENT_TYPE, "application/javascript")],
            include_str!("../../ui/mcp.js"),
        )
            .into_response()
    } else {
        let mut p = axum::response::Html(include_str!("../../ui/mcp.html")).into_response();
        p.headers_mut().insert("content-security-policy",HeaderValue::from_static("default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"));
        p
    };
    res.headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    Ok(res)
}
pub(super) fn routes() -> Router<Arc<Authority>> {
    Router::new()
        .route("/agents/mcp", get(page))
        .route("/agents/mcp/app.js", get(page))
        .route("/agents/mcp/status", get(status))
        .route("/agents/mcp/access", post(access))
        .route("/agents/mcp/operations/{id}", get(detail))
        .route("/agents/mcp/operations/{id}/start", post(start))
        .layer(DefaultBodyLimit::max(16_000))
}
