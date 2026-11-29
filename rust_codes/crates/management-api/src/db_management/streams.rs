use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
};

use super::{operator, super_admin};
use crate::{App, Error, err, internal};
use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, Query, State},
    http::HeaderMap,
    routing::{delete, get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/list_stream_configs", get(list_query))
        .route("/sites/{site_id}/stream-config", get(list_path).put(batch))
        .route("/create_stream_config", post(create))
        .route("/stream_config/update/{cfg_id}", put(update))
        .route("/delete_stream_config/{cfg_id}", delete(remove))
        .route("/group_stream_limit", get(limit))
}
#[derive(Deserialize)]
struct SiteId {
    site_id: i32,
}
#[derive(Deserialize)]
struct GroupId {
    group_id: i32,
}
#[derive(Deserialize)]
struct Create {
    site_id: i32,
    group_id: Option<i32>,
    #[serde(flatten)]
    stream: Stream,
}
#[derive(Deserialize)]
struct Batch {
    streams: Vec<Item>,
}
#[derive(Deserialize)]
struct Item {
    id: Option<i32>,
    #[serde(flatten)]
    stream: Stream,
}
#[derive(Deserialize, Serialize)]
struct Stream {
    stream_name: String,
    video_url: String,
    #[serde(default = "model")]
    model_key: String,
    #[serde(default = "yes")]
    recognition_enabled: bool,
    #[serde(default = "start")]
    work_start_hour: i32,
    #[serde(default = "end")]
    work_end_hour: i32,
    #[serde(default)]
    detect_no_safety_vest_or_helmet: bool,
    #[serde(default)]
    detect_near_machinery_or_vehicle: bool,
    #[serde(default)]
    detect_in_restricted_area: bool,
    #[serde(default)]
    detect_in_utility_pole_restricted_area: bool,
    #[serde(default)]
    detect_machinery_close_to_pole: bool,
    expire_date: Option<String>,
}
fn model() -> String {
    "yolo26n".into()
}
fn yes() -> bool {
    true
}
fn start() -> i32 {
    7
}
fn end() -> i32 {
    18
}
const FIELDS: &str = "stream_name,video_url,model_key,recognition_enabled,work_start_hour,work_end_hour,detect_no_safety_vest_or_helmet,detect_near_machinery_or_vehicle,detect_in_restricted_area,detect_in_utility_pole_restricted_area,detect_machinery_close_to_pole,expire_date";
fn error(status: u16, msg: &str) -> Error {
    err(status, json!(msg))
}
fn missing() -> Error {
    error(404, "Stream configuration not found.")
}
fn db_error(e: sqlx::Error) -> Error {
    if e.as_database_error()
        .is_some_and(|d| d.is_unique_violation())
    {
        error(400, "Stream name already exists in site.")
    } else {
        internal()
    }
}
fn group(user: &Value) -> Result<Option<i32>, Error> {
    if super_admin(user) {
        Ok(None)
    } else {
        user["group_id"]
            .as_i64()
            .and_then(|i| i32::try_from(i).ok())
            .map(Some)
            .ok_or_else(|| error(403, "Admin without group"))
    }
}
async fn site_groups(
    db: &mut PgConnection,
    id: i32,
    user: &Value,
    write: bool,
) -> Result<Vec<i32>, Error> {
    let stmt = if write {
        "SELECT id FROM sites WHERE id=$1 FOR UPDATE"
    } else {
        "SELECT id FROM sites WHERE id=$1 FOR SHARE"
    };
    sqlx::query(stmt)
        .bind(id)
        .fetch_optional(&mut *db)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| error(404, "Site not found."))?;
    let groups: Vec<i32> = sqlx::query_scalar(
        "SELECT group_id FROM site_groups WHERE site_id=$1 ORDER BY group_id FOR SHARE",
    )
    .bind(id)
    .fetch_all(db)
    .await
    .map_err(|_| internal())?;
    if group(user)?.is_some_and(|g| !groups.contains(&g)) {
        return Err(error(403, "Cannot manage other group's site"));
    }
    Ok(groups)
}
fn target_group(user: &Value, groups: &[i32], requested: Option<i32>) -> Result<i32, Error> {
    let target = group(user)?
        .or(requested)
        .or_else(|| groups.first().copied())
        .ok_or_else(|| error(400, "Site must have a group before configuring streams."))?;
    if !groups.contains(&target) {
        return Err(error(403, "Group is not associated with this site."));
    }
    Ok(target)
}
async fn limits(db: &mut PgConnection, id: i32) -> Result<(i64, i32), Error> {
    sqlx::query_as("SELECT count(s.id),g.max_allowed_streams FROM group_info g LEFT JOIN stream_configs s ON s.group_id=g.id WHERE g.id=$1 GROUP BY g.id,g.max_allowed_streams")
        .bind(id).fetch_optional(db).await.map_err(|_|internal())?.ok_or_else(|| error(404,"Group not found"))
}
async fn capacity(db: &mut PgConnection, id: i32, count: usize) -> Result<(), Error> {
    sqlx::query("SELECT id FROM group_info WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *db)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| error(404, "Group not found"))?;
    let (used, maximum) = limits(db, id).await?;
    if used + count as i64 > i64::from(maximum) {
        return Err(error(403, "Stream limit reached for group."));
    }
    Ok(())
}
async fn rows(db: &mut PgConnection, site: i32, visible: Option<i32>) -> Result<Vec<Value>, Error> {
    // Explicit response projection keeps future table-only fields private.
    let stmt = format!(
        "SELECT to_jsonb(x) FROM (SELECT s.id,{FIELDS},s.updated_at,(SELECT count(*) FROM stream_configs z WHERE z.group_id=s.group_id) total_stream_in_group,g.max_allowed_streams FROM stream_configs s JOIN group_info g ON g.id=s.group_id WHERE s.site_id=$1 AND ($2::int IS NULL OR s.group_id=$2) ORDER BY s.id) x"
    );
    sqlx::query_scalar(&stmt)
        .bind(site)
        .bind(visible)
        .fetch_all(db)
        .await
        .map_err(|_| internal())
}
async fn list(app: &App, h: &HeaderMap, peer: SocketAddr, id: i32) -> Result<Json<Value>, Error> {
    let user = operator(app, h, peer, false).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    site_groups(&mut tx, id, &user, false).await?;
    let values = rows(&mut tx, id, group(&user)?).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(json!(values)))
}
async fn list_path(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(id): Path<i32>,
) -> Result<Json<Value>, Error> {
    list(&app, &h, peer, id).await
}
async fn list_query(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Query(q): Query<SiteId>,
) -> Result<Json<Value>, Error> {
    list(&app, &h, peer, q.site_id).await
}
async fn limit(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Query(q): Query<GroupId>,
) -> Result<Json<Value>, Error> {
    let user = operator(&app, &h, peer, false).await?;
    if group(&user)?.is_some_and(|id| id != q.group_id) {
        return Err(error(403, "Permission denied."));
    }
    let mut db = app.db.acquire().await.map_err(|_| internal())?;
    let (count, max) = limits(&mut db, q.group_id).await?;
    Ok(Json(
        json!({"group_id":q.group_id,"max_allowed_streams":max,"current_streams_count":count}),
    ))
}
async fn save(
    db: &mut PgConnection,
    site: i32,
    owner: i32,
    id: Option<i32>,
    v: Stream,
) -> Result<i32, Error> {
    if let Some(date) = &v.expire_date
        && chrono::DateTime::parse_from_rfc3339(date).is_err()
        && chrono::NaiveDateTime::parse_from_str(date, "%Y-%m-%dT%H:%M:%S%.f").is_err()
    {
        return Err(error(422, "Invalid expiration timestamp."));
    }
    let value = json!(v);
    if let Some(id) = id {
        let sql = format!(
            "UPDATE stream_configs SET ({FIELDS})=(SELECT {FIELDS} FROM jsonb_populate_record(NULL::stream_configs,$1)),updated_at=now() WHERE site_id=$2 AND id=$3 RETURNING id"
        );
        return sqlx::query_scalar(&sql)
            .bind(value)
            .bind(site)
            .bind(id)
            .fetch_optional(db)
            .await
            .map_err(db_error)?
            .ok_or_else(missing);
    }
    let sql = format!(
        "INSERT INTO stream_configs(site_id,group_id,{FIELDS},updated_at) SELECT $2,$3,{FIELDS},now() FROM jsonb_populate_record(NULL::stream_configs,$1) RETURNING id"
    );
    sqlx::query_scalar(&sql)
        .bind(value)
        .bind(site)
        .bind(owner)
        .fetch_one(db)
        .await
        .map_err(db_error)
}
async fn create(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<Create>,
) -> Result<Json<Value>, Error> {
    let user = operator(&app, &h, peer, false).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let groups = site_groups(&mut tx, v.site_id, &user, true).await?;
    let owner = target_group(&user, &groups, v.group_id)?;
    capacity(&mut tx, owner, 1).await?;
    let id = save(&mut tx, v.site_id, owner, None, v.stream).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(
        json!({"id":id,"message":"Stream configuration created successfully."}),
    ))
}
async fn batch(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(site): Path<i32>,
    Json(v): Json<Batch>,
) -> Result<Json<Value>, Error> {
    let user = operator(&app, &h, peer, false).await?;
    let visible = group(&user)?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let groups = site_groups(&mut tx, site, &user, true).await?;
    let owner = target_group(&user, &groups, None)?;
    let items: Vec<(i32, i32, String)> = sqlx::query_as(
        "SELECT id,group_id,stream_name FROM stream_configs WHERE site_id=$1 FOR UPDATE",
    )
    .bind(site)
    .fetch_all(&mut *tx)
    .await
    .map_err(|_| internal())?;
    let existing: HashMap<_, _> = items.iter().map(|(id, group, _)| (*id, *group)).collect();
    let owners: HashMap<_, _> = items.iter().map(|(id, _, name)| (name, *id)).collect();
    let mut names = HashSet::new();
    for item in &v.streams {
        if !names.insert(&item.stream.stream_name) {
            return Err(error(400, "Duplicate stream names are not allowed."));
        }
        if let Some(id) = item.id
            && !existing
                .get(&id)
                .is_some_and(|g| visible.is_none_or(|v| v == *g))
        {
            return Err(missing());
        }
        if owners
            .get(&item.stream.stream_name)
            .is_some_and(|id| Some(*id) != item.id)
        {
            return Err(error(400, "Stream name already exists in site."));
        }
    }
    let additions = v.streams.iter().filter(|s| s.id.is_none()).count();
    if additions > 0 {
        capacity(&mut tx, owner, additions).await?;
    }
    for item in v.streams {
        save(&mut tx, site, owner, item.id, item.stream).await?;
    }
    let out = rows(&mut tx, site, visible).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(json!(out)))
}
async fn locked(db: &mut PgConnection, user: &Value, id: i32) -> Result<(Value, i32, i32), Error> {
    let site: i32 = sqlx::query_scalar("SELECT site_id FROM stream_configs WHERE id=$1")
        .bind(id)
        .fetch_optional(&mut *db)
        .await
        .map_err(|_| internal())?
        .ok_or_else(missing)?;
    site_groups(db, site, user, true).await?;
    let row: (Value, i32) = sqlx::query_as(
        "SELECT to_jsonb(c),group_id FROM stream_configs c WHERE id=$1 AND site_id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(site)
    .fetch_optional(db)
    .await
    .map_err(|_| internal())?
    .ok_or_else(missing)?;
    if group(user)?.is_some_and(|g| g != row.1) {
        return Err(error(403, "Cannot operate on other group"));
    }
    Ok((row.0, site, row.1))
}
async fn update(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(id): Path<i32>,
    Json(patch): Json<serde_json::Map<String, Value>>,
) -> Result<Json<Value>, Error> {
    let user = operator(&app, &h, peer, false).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let (mut v, site, owner) = locked(&mut tx, &user, id).await?;
    for field in FIELDS.split(',') {
        if let Some(new) = patch.get(field) {
            v[field] = new.clone();
        }
    }
    let stream = serde_json::from_value(v).map_err(|_| error(422, "Invalid stream settings."))?;
    save(&mut tx, site, owner, Some(id), stream).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(
        json!({"message":"Stream configuration updated successfully."}),
    ))
}
async fn remove(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(id): Path<i32>,
) -> Result<Json<Value>, Error> {
    let user = operator(&app, &h, peer, false).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    locked(&mut tx, &user, id).await?;
    sqlx::query("DELETE FROM stream_configs WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(
        json!({"message":"Stream configuration deleted successfully."}),
    ))
}
