//! Group and feature administration using the same current account authority as protected routes.
use crate::{App, Error, err, identity::local::actor, internal};
use axum::{
    Json, Router,
    extract::{ConnectInfo, Query, State},
    http::HeaderMap,
    routing::{delete, get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use uuid::Uuid;

pub fn routes() -> Router<App> {
    Router::new()
        .route("/list_features", get(features))
        .route("/create_feature", post(create_feature))
        .route("/update_feature", put(update_feature))
        .route("/delete_feature", delete(delete_feature))
        .route("/list_groups", get(groups))
        .route("/create_group", post(create_group))
        .route("/update_group", put(update_group))
        .route("/delete_group", delete(delete_group))
        .route("/update_group_feature", post(assign))
        .route("/list_group_features", get(assignments))
        .route("/me", get(me))
        .route("/admin/users", get(users))
        .route("/list_users", get(all_users))
        .route("/admin/capabilities", get(capabilities))
}
pub(crate) fn is_super(u: &Value) -> bool {
    u["username"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("ChangDar"))
        && u["role"]
            .as_str()
            .is_some_and(|s| matches!(s, "admin" | "super_admin"))
}
pub(crate) async fn admin(
    app: &App,
    h: &HeaderMap,
    peer: SocketAddr,
    super_only: bool,
) -> Result<Value, Error> {
    let a = actor(app, h, peer).await?;
    if is_super(&a) {
        return Ok(a);
    }
    if super_only {
        return Err(err(403, json!("Super admin only")));
    }
    if a["role"] != "admin" {
        return Err(err(403, json!("Admin required")));
    }
    Ok(a)
}
async fn features(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    admin(&app, &h, p, true).await?;
    let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'feature_name',feature_name,'description',description) FROM features ORDER BY id").fetch_all(&app.db).await.map_err(|_|internal())?;
    Ok(Json(json!(rows)))
}
#[derive(Deserialize)]
struct NewFeature {
    feature_name: String,
    description: Option<String>,
}
#[derive(Deserialize)]
struct FeatureEdit {
    feature_id: i32,
    new_name: Option<String>,
    new_description: Option<String>,
}
async fn create_feature(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<NewFeature>,
) -> Result<Json<Value>, Error> {
    admin(&app, &h, p, true).await?;
    let id:i32=sqlx::query_scalar("INSERT INTO features(feature_name,description,updated_at) VALUES($1,$2,now()) RETURNING id").bind(&v.feature_name).bind(&v.description).fetch_one(&app.db).await.map_err(|_|internal())?;
    Ok(Json(
        json!({"id":id,"feature_name":v.feature_name,"description":v.description}),
    ))
}
async fn update_feature(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<FeatureEdit>,
) -> Result<Json<Value>, Error> {
    admin(&app, &h, p, true).await?;
    let name = v
        .new_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::trim);
    if name.is_none() && v.new_description.is_none() {
        return Err(err(400, json!("Nothing to update")));
    }
    let q=sqlx::query("UPDATE features SET feature_name=coalesce($2,feature_name), description=coalesce($3,description),updated_at=now() WHERE id=$1").bind(v.feature_id).bind(name).bind(v.new_description.as_deref().map(str::trim)).execute(&app.db).await.map_err(|_|internal())?;
    if q.rows_affected() == 0 {
        return Err(err(404, json!("Feature not found")));
    }
    Ok(Json(json!({"message":"Feature updated successfully."})))
}
async fn delete_feature(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<FeatureEdit>,
) -> Result<Json<Value>, Error> {
    admin(&app, &h, p, true).await?;
    let q = sqlx::query("DELETE FROM features WHERE id=$1")
        .bind(v.feature_id)
        .execute(&app.db)
        .await
        .map_err(|_| internal())?;
    if q.rows_affected() == 0 {
        return Err(err(404, json!("Feature not found")));
    }
    Ok(Json(json!({"message":"Feature deleted successfully."})))
}
#[derive(Deserialize)]
struct NewGroup {
    name: String,
    uniform_number: String,
}
#[derive(Deserialize)]
struct GroupEdit {
    group_id: i32,
    new_name: Option<String>,
    new_uniform_number: Option<String>,
}
#[derive(Deserialize)]
struct Assignment {
    group_id: i32,
    feature_ids: Vec<i32>,
}
fn own_group(u: &Value) -> Result<Option<i32>, Error> {
    if is_super(u) {
        return Ok(None);
    }
    u["group_id"]
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .map(Some)
        .ok_or_else(|| err(403, json!("Admin without group")))
}
async fn groups(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    let u = admin(&app, &h, p, false).await?;
    let group = own_group(&u)?;
    let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'name',name,'uniform_number',uniform_number) FROM group_info WHERE ($1::int IS NULL OR id=$1) ORDER BY id")
        .bind(group).fetch_all(&app.db).await.map_err(|_|internal())?;
    Ok(Json(json!(rows)))
}
async fn create_group(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<NewGroup>,
) -> Result<Json<Value>, Error> {
    admin(&app, &h, p, true).await?;
    let id:i32=sqlx::query_scalar("INSERT INTO group_info(name,uniform_number,max_allowed_streams,updated_at) VALUES($1,$2,8,now()) RETURNING id").bind(&v.name).bind(&v.uniform_number).fetch_one(&app.db).await.map_err(|e|if e.as_database_error().and_then(|e|e.code()).is_some_and(|s|s.starts_with("23")){err(400,json!("Uniform number must be unique and exactly 8 digits."))}else{internal()})?;
    Ok(Json(
        json!({"id":id,"name":v.name,"uniform_number":v.uniform_number}),
    ))
}
async fn update_group(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<GroupEdit>,
) -> Result<Json<Value>, Error> {
    admin(&app, &h, p, true).await?;
    let name = v
        .new_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::trim);
    let uniform = v.new_uniform_number.as_deref().filter(|s| !s.is_empty());
    if name.is_none() && uniform.is_none() {
        return Err(err(400, json!("Nothing to update.")));
    }
    if uniform.is_some_and(|s| s.len() != 8 || !s.bytes().all(|v| v.is_ascii_digit())) {
        return Err(err(400, json!("Uniform number must be exactly 8 digits.")));
    }
    let q=sqlx::query("UPDATE group_info SET name=coalesce($2,name),uniform_number=coalesce($3,uniform_number),updated_at=now() WHERE id=$1").bind(v.group_id).bind(name).bind(uniform).execute(&app.db).await.map_err(|_|internal())?;
    if q.rows_affected() == 0 {
        return Err(err(404, json!("Group not found.")));
    }
    Ok(Json(json!({"message":"Group updated successfully."})))
}
async fn delete_group(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<GroupEdit>,
) -> Result<Json<Value>, Error> {
    admin(&app, &h, p, true).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    sqlx::query("SELECT id FROM group_info WHERE id=$1 FOR UPDATE")
        .bind(v.group_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| err(404, json!("Group not found.")))?;
    sqlx::query("UPDATE users SET group_id=NULL,updated_at=now() WHERE group_id=$1")
        .bind(v.group_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    sqlx::query("DELETE FROM group_info WHERE id=$1")
        .bind(v.group_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(json!({"message":"Group deleted successfully."})))
}
async fn assign(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<Assignment>,
) -> Result<Json<Value>, Error> {
    admin(&app, &h, p, true).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    sqlx::query("SELECT id FROM group_info WHERE id=$1 FOR UPDATE")
        .bind(v.group_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| err(404, json!("Group not found")))?;
    sqlx::query("DELETE FROM group_features WHERE group_id=$1")
        .bind(v.group_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    sqlx::query("INSERT INTO group_features(group_id,feature_id) SELECT $1,unnest($2::int[])")
        .bind(v.group_id)
        .bind(&v.feature_ids)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(
        json!({"message":"Group features updated successfully."}),
    ))
}
async fn assignments(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    admin(&app, &h, p, true).await?;
    let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('group_id',g.id,'group_name',g.name,'feature_ids',coalesce(jsonb_agg(gf.feature_id ORDER BY gf.feature_id) FILTER(WHERE gf.feature_id IS NOT NULL),'[]')) FROM group_info g LEFT JOIN group_features gf ON g.id=gf.group_id GROUP BY g.id ORDER BY g.id").fetch_all(&app.db).await.map_err(|_|internal())?;
    Ok(Json(json!(rows)))
}
async fn me(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    let u = actor(&app, &h, p).await?;
    let result:Value=sqlx::query_scalar("SELECT jsonb_build_object('id',u.id,'username',u.username,'display_name',trim(concat_ws(' ',p.given_name,p.family_name)),'role',u.role,'group_id',u.group_id,'status',u.status,'feature_names',coalesce((SELECT jsonb_agg(f.feature_name ORDER BY f.id) FROM group_features gf JOIN features f ON f.id=gf.feature_id WHERE gf.group_id=u.group_id),'[]')) FROM users u LEFT JOIN user_profiles p ON p.user_id=u.id WHERE u.id=$1 AND u.status='active'").bind(u["id"].as_i64().unwrap() as i32).fetch_one(&app.db).await.map_err(|_|internal())?;
    Ok(Json(result))
}
pub(crate) const USER_READ: &str = r#"SELECT jsonb_build_object('id',u.id,'username',u.username,'role',u.role,'status',u.status,
        'email_verified_at',u.email_verified_at,'created_at',u.created_at,'updated_at',u.updated_at,'group_id',u.group_id,'group_name',g.name,
        'group',CASE WHEN g.id IS NOT NULL THEN jsonb_build_object('id',g.id,'name',g.name,'uniform_number',g.uniform_number) END,
        'profile',CASE WHEN p.user_id IS NOT NULL THEN jsonb_build_object('family_name',p.family_name,'middle_name',p.middle_name,'given_name',p.given_name,'email',p.email,'mobile_number',p.mobile_number,'created_at',p.created_at,'updated_at',p.updated_at) END)
        FROM users u LEFT JOIN group_info g ON g.id=u.group_id LEFT JOIN user_profiles p ON p.user_id=u.id"#;
pub(crate) async fn read_one(app: &App, id: i32) -> Result<Value, Error> {
    sqlx::query_scalar(&format!("{USER_READ} WHERE u.id=$1"))
        .bind(id)
        .fetch_optional(&app.db)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| err(404, json!("User not found.")))
}
#[derive(Deserialize)]
struct Page {
    cursor: Option<i32>,
    page_size: Option<i32>,
}
async fn read_users(
    app: &App,
    u: &Value,
    cursor: i32,
    limit: Option<i32>,
) -> Result<Vec<Value>, Error> {
    let group = own_group(u)?;
    let tenant = if group.is_some() {
        u["tenant_id"].as_str().and_then(|v| v.parse::<Uuid>().ok())
    } else {
        None
    };
    let query = format!(
        "{USER_READ} WHERE u.id>$1 AND ($2::int IS NULL OR (u.group_id=$2 AND u.tenant_id=$3)) ORDER BY u.id LIMIT $4"
    );
    sqlx::query_scalar(&query)
        .bind(cursor)
        .bind(group)
        .bind(tenant)
        .bind(limit)
        .fetch_all(&app.db)
        .await
        .map_err(|_| internal())
}
async fn users(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>, Error> {
    let a = admin(&app, &h, p, false).await?;
    let n = q.page_size.unwrap_or(50);
    let cursor = q.cursor.unwrap_or(0);
    if !(1..=100).contains(&n) || cursor < 0 {
        return Err(err(422, json!("invalid pagination")));
    }
    let mut rows = read_users(&app, &a, cursor, Some(n + 1)).await?;
    let more = rows.len() > n as usize;
    rows.truncate(n as usize);
    Ok(Json(
        json!({"next_cursor":if more{rows.last().and_then(|v|v["id"].as_i64())}else{None},"items":rows}),
    ))
}
async fn all_users(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    let a = admin(&app, &h, p, false).await?;
    Ok(Json(json!(read_users(&app, &a, 0, None).await?)))
}
async fn capabilities(
    State(app): State<App>,
    ConnectInfo(p): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    let u = admin(&app, &h, p, false).await?;
    let all = is_super(&u);
    Ok(Json(
        json!({"scope":if all{"all_groups"}else{"own_group"},"managed_group_id":if all{Value::Null}else{u["group_id"].clone()},
        "can_create_users":true,"can_reset_passwords":true,"can_suspend_users":true,"can_delete_users":true,"can_manage_groups":all,"can_manage_group_features":all,"can_assign_group_admins":all}),
    ))
}
