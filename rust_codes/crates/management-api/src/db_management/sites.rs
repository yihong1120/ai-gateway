use super::{operator, super_admin};
use crate::{App, Error, err, internal};
use axum::{
    Json, Router,
    extract::{ConnectInfo, State},
    http::{HeaderMap, Uri},
    routing::{delete, get, post, put},
};
use base64::{Engine, engine::general_purpose::URL_SAFE};
use redis::aio::MultiplexedConnection;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::net::SocketAddr;

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/list_sites", get(list))
        .route("/create_site", post(create))
        .route("/update_site", put(rename))
        .route("/delete_site", delete(remove))
        .route("/add_user_to_site", post(user_link))
        .route("/remove_user_from_site", post(user_link))
        .route("/add_group_to_site", post(group_link))
        .route("/remove_group_from_site", post(group_link))
}
fn error(n: u16, msg: &str) -> Error {
    err(n, json!(msg))
}
fn host_unavailable() -> Error {
    error(503, "host_integration_not_configured")
}

// The companion host's recipient index is revisioned. A bare gateway database
// intentionally lacks that revision column, matching the optional Python adapter.
async fn host(app: &App) -> Result<MultiplexedConnection, Error> {
    let ready:bool=sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid=to_regclass('sites') AND attname='recipient_revision' AND NOT attisdropped) AND to_regclass('site_notification_preferences') IS NOT NULL")
        .fetch_one(&app.db).await.map_err(|_|host_unavailable())?;
    if !ready {
        return Err(host_unavailable());
    }
    app.redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| host_unavailable())
}
fn group(user: &Value) -> Result<Option<i32>, Error> {
    if super_admin(user) {
        return Ok(None);
    }
    user["group_id"]
        .as_i64()
        .and_then(|x| i32::try_from(x).ok())
        .map(Some)
        .ok_or_else(|| error(403, "Admin without group"))
}
async fn scope(
    db: &mut PgConnection,
    site: i32,
    user: &Value,
) -> Result<(String, Vec<i32>), Error> {
    let name: String = sqlx::query_scalar("SELECT name FROM sites WHERE id=$1 FOR UPDATE")
        .bind(site)
        .fetch_optional(&mut *db)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| error(404, "Site not found."))?;
    let groups: Vec<i32> = sqlx::query_scalar(
        "SELECT group_id FROM site_groups WHERE site_id=$1 ORDER BY group_id FOR SHARE",
    )
    .bind(site)
    .fetch_all(db)
    .await
    .map_err(|_| internal())?;
    if group(user)?.is_some_and(|g| !groups.contains(&g)) {
        return Err(error(403, "Cannot manage other group's site"));
    }
    Ok((name, groups))
}
async fn sites(
    db: &mut PgConnection,
    visible: Option<i32>,
    site: Option<i32>,
) -> Result<Vec<Value>, Error> {
    sqlx::query_scalar("SELECT jsonb_build_object('id',s.id,'name',s.name,
        'group_ids',ARRAY(SELECT g.id FROM site_groups sg JOIN group_info g ON g.id=sg.group_id WHERE sg.site_id=s.id AND ($1::int IS NULL OR g.id=$1) ORDER BY g.id),
        'group_names',ARRAY(SELECT g.name FROM site_groups sg JOIN group_info g ON g.id=sg.group_id WHERE sg.site_id=s.id AND ($1::int IS NULL OR g.id=$1) ORDER BY g.id),
        'user_ids',ARRAY(SELECT u.id FROM user_sites us JOIN users u ON u.id=us.user_id WHERE us.site_id=s.id AND ($1::int IS NULL OR u.group_id=$1) ORDER BY u.id))
        FROM sites s WHERE ($1::int IS NULL OR EXISTS(SELECT 1 FROM site_groups sg WHERE sg.site_id=s.id AND sg.group_id=$1)) AND ($2::int IS NULL OR s.id=$2) ORDER BY s.id")
        .bind(visible).bind(site).fetch_all(db).await.map_err(|_|internal())
}
async fn list(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    host(&app).await?;
    let user = operator(&app, &h, peer, false).await?;
    let mut db = app.db.acquire().await.map_err(|_| internal())?;
    Ok(Json(json!(sites(&mut db, group(&user)?, None).await?)))
}
#[derive(Deserialize)]
struct Create {
    name: String,
    #[serde(default)]
    group_ids: Vec<i32>,
}
#[derive(Deserialize)]
struct Rename {
    site_id: i32,
    new_name: String,
}
#[derive(Deserialize)]
struct Site {
    site_id: i32,
}
#[derive(Deserialize)]
struct User {
    site_id: i32,
    user_id: i32,
}
#[derive(Deserialize)]
struct Group {
    site_id: i32,
    group_id: i32,
}

async fn link_group(db: &mut PgConnection, site: i32, group: i32) -> Result<(), Error> {
    sqlx::query("INSERT INTO site_groups(site_id,group_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
        .bind(site)
        .bind(group)
        .execute(&mut *db)
        .await
        .map_err(|_| internal())?;
    sqlx::query("INSERT INTO site_notification_preferences(site_id,user_id,is_enabled,updated_at) SELECT $1,id,true,now() FROM users WHERE group_id=$2 ON CONFLICT(user_id,site_id) DO NOTHING").bind(site).bind(group).execute(db).await.map_err(|_|internal())?;
    Ok(())
}
async fn link_user(db: &mut PgConnection, site: i32, id: i32) -> Result<(), Error> {
    sqlx::query("INSERT INTO user_sites(site_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
        .bind(site)
        .bind(id)
        .execute(&mut *db)
        .await
        .map_err(|_| internal())?;
    sqlx::query("INSERT INTO site_notification_preferences(site_id,user_id,is_enabled,updated_at) VALUES($1,$2,true,now()) ON CONFLICT(user_id,site_id) DO NOTHING").bind(site).bind(id).execute(db).await.map_err(|_|internal())?;
    Ok(())
}
async fn invalidate(redis: &mut MultiplexedConnection, name: &str) -> Result<(), Error> {
    redis::cmd("DEL")
        .arg(format!("site_notification_users:{name}"))
        .arg(format!("site_notification_users_ready:{name}"))
        .query_async::<i64>(redis)
        .await
        .map_err(|_| host_unavailable())?;
    Ok(())
}
async fn refresh(app: &App, redis: &mut MultiplexedConnection, name: &str) -> Result<(), Error> {
    // The row lock serializes a revision snapshot with host-side invalidation.
    // The host reader compares ready with the database revision before delivery.
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let version: Option<(i32, String)> =
        sqlx::query_as("SELECT id,recipient_revision::text FROM sites WHERE name=$1 FOR SHARE")
            .bind(name)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| internal())?;
    if let Some((site, version)) = version {
        let users:Vec<i32>=sqlx::query_scalar("SELECT u.id FROM site_notification_preferences p JOIN users u ON u.id=p.user_id WHERE p.site_id=$1 AND p.is_enabled AND u.status='active' AND (u.role='super_admin' OR (EXISTS(SELECT 1 FROM user_sites us WHERE us.site_id=$1 AND us.user_id=u.id) AND EXISTS(SELECT 1 FROM site_groups sg WHERE sg.site_id=$1 AND sg.group_id=u.group_id)))").bind(site).fetch_all(&mut *tx).await.map_err(|_|internal())?;
        let cache = format!("site_notification_users:{name}");
        let ready = format!("site_notification_users_ready:{name}");
        let mut pipe = redis::pipe();
        pipe.atomic().del(&cache).ignore().del(&ready).ignore();
        if !users.is_empty() {
            pipe.sadd(&cache, &users)
                .ignore()
                .expire(&cache, 300)
                .ignore();
        }
        pipe.set_ex(ready, format!("{site}:{version}"), 300)
            .ignore()
            .query_async::<()>(redis)
            .await
            .map_err(|_| host_unavailable())?;
    } else {
        invalidate(redis, name).await?;
    }
    tx.commit().await.map_err(|_| internal())
}
async fn create(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<Create>,
) -> Result<Json<Value>, Error> {
    host(&app).await?;
    let u = operator(&app, &h, peer, false).await?;
    let visible = group(&u)?;
    if visible.is_some_and(|n| v.group_ids.iter().any(|id| *id != n)) {
        return Err(error(403, "Cannot operate on other group"));
    }
    let mut groups = visible.map(|id| vec![id]).unwrap_or(v.group_ids);
    groups.sort_unstable();
    groups.dedup();
    if groups.is_empty() {
        return Err(error(400, "group_id is required for new site"));
    }
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let id: i32 = sqlx::query_scalar(
        "INSERT INTO sites(name,created_at,updated_at) VALUES($1,now(),now()) RETURNING id",
    )
    .bind(v.name)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| internal())?;
    for group in groups {
        link_group(&mut tx, id, group).await?;
    }
    if let Some(actor) =
        sqlx::query_scalar::<_, i32>("SELECT id FROM users WHERE username='ChangDar'")
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| internal())?
    {
        link_user(&mut tx, id, actor).await?;
    }
    let body = sites(&mut tx, visible, Some(id))
        .await?
        .pop()
        .ok_or_else(internal)?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(body))
}
async fn rename(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<Rename>,
) -> Result<Json<Value>, Error> {
    let mut redis = host(&app).await?;
    let user = operator(&app, &h, peer, false).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let (old, _) = scope(&mut tx, v.site_id, &user).await?;
    sqlx::query("UPDATE sites SET name=$2,updated_at=now() WHERE id=$1")
        .bind(v.site_id)
        .bind(&v.new_name)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    invalidate(&mut redis, &old).await?;
    tx.commit().await.map_err(|_| internal())?;
    refresh(&app, &mut redis, &v.new_name).await?;
    Ok(Json(json!({"message":"Site updated successfully."})))
}
async fn remove(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<Site>,
) -> Result<Json<Value>, Error> {
    let mut redis = host(&app).await?;
    let user = operator(&app, &h, peer, false).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let (name, _) = scope(&mut tx, v.site_id, &user).await?;
    redis::cmd("INCR")
        .arg(format!(
            "stream_metadata_generation:{}",
            URL_SAFE.encode(&name)
        ))
        .query_async::<i64>(&mut redis)
        .await
        .map_err(|_| host_unavailable())?;
    invalidate(&mut redis, &name).await?;
    sqlx::query("INSERT INTO site_media_cleanup_jobs(path,attempt_count,created_at) SELECT DISTINCT image_path,0,now() FROM violations WHERE site=$1 AND image_path IS NOT NULL ON CONFLICT(path) DO UPDATE SET attempt_count=0,last_error=NULL,completed_at=NULL,lease_token=NULL,lease_expires_at=NULL").bind(&name).execute(&mut *tx).await.map_err(|_|internal())?;
    sqlx::query("DELETE FROM user_sites WHERE site_id=$1")
        .bind(v.site_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    sqlx::query("DELETE FROM sites WHERE id=$1")
        .bind(v.site_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(
        json!({"message":"Site and related data deleted successfully."}),
    ))
}
async fn user_link(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    uri: Uri,
    h: HeaderMap,
    Json(v): Json<User>,
) -> Result<Json<Value>, Error> {
    let mut redis = host(&app).await?;
    let user = operator(&app, &h, peer, false).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let (name, groups) = scope(&mut tx, v.site_id, &user).await?;
    let (username, target): (String, Option<i32>) =
        sqlx::query_as("SELECT username,group_id FROM users WHERE id=$1 FOR SHARE")
            .bind(v.user_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| internal())?
            .ok_or_else(|| error(404, "User not found."))?;
    let add = uri.path().ends_with("/add_user_to_site");
    if username.eq_ignore_ascii_case("ChangDar") {
        return Err(error(
            403,
            if add {
                "Cannot modify super admin's site membership."
            } else {
                "Cannot remove super admin from site."
            },
        ));
    }
    if group(&user)?.is_some_and(|g| Some(g) != target) {
        return Err(error(403, "Cannot operate on other group"));
    }
    if add {
        if !target.is_some_and(|g| groups.contains(&g)) {
            return Err(error(403, "User and site must belong to the same group."));
        }
        link_user(&mut tx, v.site_id, v.user_id).await?;
    } else {
        sqlx::query("DELETE FROM user_sites WHERE site_id=$1 AND user_id=$2")
            .bind(v.site_id)
            .bind(v.user_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| internal())?;
        if !target.is_some_and(|g| groups.contains(&g)) {
            sqlx::query(
                "DELETE FROM site_notification_preferences WHERE site_id=$1 AND user_id=$2",
            )
            .bind(v.site_id)
            .bind(v.user_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| internal())?;
        }
    }
    invalidate(&mut redis, &name).await?;
    tx.commit().await.map_err(|_| internal())?;
    refresh(&app, &mut redis, &name).await?;
    Ok(Json(
        json!({"message":if add{"User linked to site successfully."}else{"User unlinked from site successfully."}}),
    ))
}
async fn group_link(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    uri: Uri,
    h: HeaderMap,
    Json(v): Json<Group>,
) -> Result<Json<Value>, Error> {
    let mut redis = host(&app).await?;
    let user = operator(&app, &h, peer, false).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let (name, _) = scope(&mut tx, v.site_id, &user).await?;
    if group(&user)?.is_some_and(|id| id != v.group_id) {
        return Err(error(403, "Cannot operate on other group"));
    }
    let add = uri.path().ends_with("/add_group_to_site");
    if add {
        link_group(&mut tx, v.site_id, v.group_id).await?;
    } else {
        sqlx::query("DELETE FROM site_groups WHERE site_id=$1 AND group_id=$2")
            .bind(v.site_id)
            .bind(v.group_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| internal())?;
        sqlx::query("DELETE FROM site_notification_preferences p WHERE p.site_id=$1 AND p.user_id IN (SELECT id FROM users WHERE group_id=$2) AND NOT EXISTS(SELECT 1 FROM user_sites s WHERE s.site_id=$1 AND s.user_id=p.user_id)").bind(v.site_id).bind(v.group_id).execute(&mut *tx).await.map_err(|_|internal())?;
    }
    invalidate(&mut redis, &name).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(
        json!({"message":if add{"Group linked to site successfully."}else{"Group unlinked from site successfully."}}),
    ))
}
