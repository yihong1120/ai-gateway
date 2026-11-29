use super::*;
use axum::{
    extract::{Path, Query},
    routing::{get, patch},
};

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/list_pending_users", get(pending))
        .route("/approve_user_signup", put(approve))
        .route("/admin/users/{id}/approval", patch(review))
}
#[derive(Deserialize)]
struct Page {
    cursor: Option<i32>,
    page_size: Option<i32>,
}
async fn pending(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Query(v): Query<Page>,
) -> Result<Json<Value>, Error> {
    let a = admin(&app, &h, peer, false).await?;
    let scope = if is_super(&a) {
        None
    } else {
        Some(tenant(&a)?)
    };
    let size = v.page_size.unwrap_or(50);
    let cursor = v.cursor.unwrap_or(0);
    if !(1..=100).contains(&size) || cursor < 0 {
        return Err(message(422, "invalid pagination"));
    }
    let query = format!(
        "WITH base(id,item) AS (SELECT outer_user.id,({} WHERE u.id=outer_user.id) FROM users outer_user WHERE outer_user.id>$1 AND outer_user.role='user' AND outer_user.status='pending_admin_approval' AND outer_user.email_verified_at IS NOT NULL AND outer_user.group_id IS NULL AND ($2::uuid IS NULL OR outer_user.tenant_id=$2) ORDER BY outer_user.id LIMIT $3) SELECT base.item || jsonb_build_object('email',base.item->'profile'->'email','provider',coalesce((SELECT string_agg(DISTINCT provider,',' ORDER BY provider) FROM user_identities WHERE user_id=base.id),'password'),'terms_version',c.terms_version,'privacy_version',c.privacy_version,'ai_terms_version',c.ai_terms_version,'notification_consent',c.notification_consent) FROM base LEFT JOIN LATERAL (SELECT terms_version,privacy_version,ai_terms_version,notification_consent FROM user_consents WHERE user_id=base.id ORDER BY accepted_at DESC,id DESC LIMIT 1) c ON true ORDER BY base.id",
        crate::identity::directory::USER_READ
    );
    let mut items: Vec<Value> = sqlx::query_scalar(&query)
        .bind(cursor)
        .bind(scope)
        .bind(size + 1)
        .fetch_all(&app.db)
        .await
        .map_err(|_| internal())?;
    let more = items.len() > size as usize;
    items.truncate(size as usize);
    let next = if more {
        items.last().and_then(|v| v["id"].as_i64())
    } else {
        None
    };
    Ok(Json(json!({"items":items,"next_cursor":next})))
}
#[derive(Deserialize)]
struct Approval {
    user_id: i32,
    group_id: Option<i32>,
}
#[derive(Deserialize)]
struct Review {
    decision: Option<String>,
    group_id: Option<i32>,
}
async fn decide(
    app: &App,
    a: &Value,
    id: i32,
    group_id: Option<i32>,
    approve: bool,
) -> Result<Json<Value>, Error> {
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let row=sqlx::query("SELECT username,tenant_id, role='user' AND status='pending_admin_approval' AND group_id IS NULL AND email_verified_at IS NOT NULL AS reviewable FROM users WHERE id=$1 FOR UPDATE").bind(id).fetch_optional(&mut *tx).await.map_err(|_|internal())?.ok_or_else(||message(404,"User not found."))?;
    protected(row.get("username"))?;
    if !is_super(a) && row.get::<Uuid, _>("tenant_id") != tenant(a)? {
        return Err(message(403, "Cannot manage users in another tenant."));
    }
    if !row.get::<bool, _>("reviewable") {
        return Err(message(400, "User is not awaiting signup approval."));
    }
    if approve {
        let g = group(a, group_id, true)?.ok_or_else(|| message(400, "group_id is required."))?;
        sqlx::query("SELECT id FROM group_info WHERE id=$1 FOR KEY SHARE")
            .bind(g)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| internal())?
            .ok_or_else(|| message(404, "Group not found."))?;
        sqlx::query("UPDATE users SET group_id=$2,status='active',updated_at=now() WHERE id=$1")
            .bind(id)
            .bind(g)
            .execute(&mut *tx)
            .await
            .map_err(|_| internal())?;
        seed(&mut tx, g, id).await?;
    } else {
        sqlx::query("UPDATE users SET status='rejected',updated_at=now() WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|_| internal())?;
    }
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(read_one(app, id).await?))
}
async fn approve(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<Approval>,
) -> Result<Json<Value>, Error> {
    let a = admin(&app, &h, peer, false).await?;
    decide(&app, &a, v.user_id, v.group_id, true).await
}
async fn review(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(id): Path<i32>,
    Json(v): Json<Review>,
) -> Result<Json<Value>, Error> {
    let a = admin(&app, &h, peer, false).await?;
    let approve = match v.decision.as_deref().unwrap_or("approved") {
        "approved" => true,
        "rejected" => false,
        _ => return Err(bad()),
    };
    decide(&app, &a, id, v.group_id, approve).await
}
