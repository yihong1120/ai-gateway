use super::*;
use argon2::{
    Argon2, PasswordHasher,
    password_hash::{SaltString, rand_core::OsRng},
};
use axum::extract::Path;
use serde::Deserialize;

fn missing() -> Error {
    problem(404, "Open WebUI 使用者不存在。")
}
pub(super) async fn target(app: &App, id: &str) -> Api<Value> {
    let full: Value = sqlx::query_scalar("SELECT to_jsonb(u) FROM \"user\" u WHERE id=$1")
        .bind(id)
        .fetch_optional(&app.db)
        .await
        .map_err(|_| offline())?
        .ok_or_else(missing)?;
    let mut model = json!({});
    for key in [
        "id",
        "email",
        "username",
        "role",
        "name",
        "profile_image_url",
        "profile_banner_image_url",
        "bio",
        "gender",
        "date_of_birth",
        "timezone",
        "presence_state",
        "status_emoji",
        "status_message",
        "status_expires_at",
        "info",
        "variables",
        "settings",
        "oauth",
        "scim",
        "last_active_at",
        "updated_at",
        "created_at",
    ] {
        model[key] = full[key].clone();
    }
    if model["profile_image_url"]
        .as_str()
        .is_none_or(str::is_empty)
    {
        model["profile_image_url"] = json!(format!("/api/v1/users/{id}/profile/image"));
    }
    if !model["variables"].is_object() {
        model["variables"] = json!({});
    }
    Ok(model)
}
#[derive(Deserialize)]
pub(super) struct ChangePassword {
    password: String,
    new_password: String,
}
pub(super) async fn password(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<ChangePassword>,
) -> Api<Json<bool>> {
    let a = app.owner(&h, false).await?;
    let sub = a.subject.as_deref().ok_or_else(expired)?;
    let access = oauth::access(&app, &a, &h).await?;
    let info = oauth::userinfo(&app, &access, sub).await?;
    let username = info["preferred_username"].as_str().ok_or_else(expired)?;
    let result = app
        .http
        .post(issuer_url(&app, "/protocol/openid-connect/token"))
        .form(&[
            ("grant_type", "password"),
            ("client_id", &app.config.client),
            ("client_secret", &app.config.secret),
            ("username", username),
            ("password", &v.password),
            ("scope", "openid"),
        ])
        .send()
        .await
        .map_err(|_| offline())?;
    if matches!(result.status().as_u16(), 400 | 401) {
        return Err(problem(400, "目前密碼不正確。"));
    }
    if result.status() != 200 {
        return Err(problem(503, "Keycloak 密碼驗證暫時無法使用。"));
    }
    let token = reply(result, 200, "Keycloak 密碼驗證暫時無法使用。").await?;
    oauth::userinfo(
        &app,
        token["access_token"].as_str().ok_or_else(offline)?,
        sub,
    )
    .await
    .map_err(|e| {
        if e.0 == 401 {
            problem(403, "目前密碼不屬於登入中的帳號。")
        } else {
            e
        }
    })?;
    app.canonical(
        Method::PUT,
        &["me", "password"],
        &access,
        Some(&json!({"new_password":v.new_password})),
        200,
    )
    .await
    .map_err(|e| {
        if e.1 == "keycloak_password_policy_rejected" {
            problem(e.0, "新密碼不符合密碼政策，且不可重複使用最近 5 組密碼。")
        } else {
            e
        }
    })?;
    // The host checks the stamp when accepting HTTP and Socket.IO messages.
    // Preserve enrolled MFA factors while clearing every outstanding challenge.
    let stamp = Uuid::new_v4().to_string();
    let revision = Uuid::new_v4().to_string();
    let res=sqlx::query("UPDATE auth SET session_stamp=$2,mfa=CASE WHEN mfa IS NULL OR mfa::jsonb='null'::jsonb THEN NULL ELSE mfa::jsonb || jsonb_build_object('login_challenge',NULL,'manage_challenge',NULL,'reset_ticket',NULL,'revision',$3::text) END WHERE id=$1")
        .bind(&a.id).bind(stamp).bind(revision).execute(&app.db).await.map_err(|_|offline())?;
    if res.rows_affected() != 1 {
        return Err(offline());
    }
    Ok(Json(true))
}
#[derive(Deserialize)]
pub(super) struct New {
    name: String,
    email: String,
    password: String,
    profile_image_url: Option<String>,
    role: Option<String>,
    username: Option<String>,
    group_id: Option<i32>,
    family_name: Option<String>,
    given_name: Option<String>,
}
fn image(value: Option<&str>) -> String {
    let Some(s) = value else {
        return "/user.png".into();
    };
    if matches!(s, "/user.png" | "/favicon.png")
        || s.starts_with("/api/v1/users/")
            && s.ends_with("/profile/image")
            && s.split('/')
                .nth(4)
                .is_some_and(|id| Uuid::parse_str(id).is_ok())
    {
        return s.into();
    }
    if let Ok(u) = Url::parse(s)
        && matches!(u.scheme(), "https" | "http")
        && u.host().is_some()
        && u.username().is_empty()
        && u.password().is_none()
    {
        return s.into();
    }
    "/user.png".into()
}
async fn new_local(app: &App, v: &New, email: &str, role: &str, sub: &str) -> Api<String> {
    let mut tx = app.db.begin().await.map_err(|_| offline())?;
    let id = Uuid::new_v4().to_string();
    let stamp = Uuid::new_v4().to_string();
    let hash = tokio::task::spawn_blocking(|| {
        Argon2::default()
            .hash_password(
                Uuid::new_v4().to_string().as_bytes(),
                &SaltString::generate(&mut OsRng),
            )
            .map(|v| v.to_string())
    })
    .await
    .map_err(|_| offline())?
    .map_err(|_| offline())?;
    sqlx::query(
        "INSERT INTO auth(id,email,password,active,session_stamp) VALUES($1,$2,$3,true,$4)",
    )
    .bind(&id)
    .bind(email)
    .bind(hash)
    .bind(stamp)
    .execute(&mut *tx)
    .await
    .map_err(|_| offline())?;
    sqlx::query("INSERT INTO \"user\"(id,email,role,name,profile_image_url,oauth,variables,created_at,updated_at,last_active_at) VALUES($1,$2,$3,$4,$5,$6,'{}',$7,$7,$7)")
        .bind(&id).bind(email).bind(role).bind(v.name.trim()).bind(image(v.profile_image_url.as_deref())).bind(json!({"oidc":{"sub":sub}})).bind(now()).execute(&mut *tx).await.map_err(|_|offline())?;
    tx.commit().await.map_err(|_| offline())?;
    Ok(id)
}
pub(super) async fn create(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<New>,
) -> Api<Json<Value>> {
    let a = app.owner(&h, true).await?;
    let email = v.email.trim().to_lowercase();
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM \"user\" WHERE lower(email)=$1)")
            .bind(&email)
            .fetch_one(&app.db)
            .await
            .map_err(|_| offline())?;
    if exists {
        return Err(problem(409, "電子郵件已存在。"));
    }
    let access = oauth::access(&app, &a, &h).await?;
    let role = if v.role.as_deref() == Some("admin") {
        "admin"
    } else {
        "user"
    };
    let payload = json!({"username":v.username.as_deref().filter(|s|!s.is_empty()).unwrap_or(&email),"password":v.password,"role":role,"openwebui_role":v.role.as_deref().unwrap_or("pending"),"group_id":v.group_id,
     "profile":{"family_name":v.family_name.as_deref().unwrap_or(""),"given_name":v.given_name.as_deref().filter(|s|!s.is_empty()).unwrap_or(v.name.trim()),"email":email,"middle_name":null,"mobile_number":null},"force_password_change":false});
    let canonical = app
        .canonical(Method::POST, &[], &access, Some(&payload), 201)
        .await?;
    let sub = canonical["keycloak_subject"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(offline)?;
    let uid = canonical["user"]["id"].as_i64().ok_or_else(offline)?;
    match new_local(&app, &v, &email, role, sub).await {
        Ok(id) => Ok(Json(target(&app, &id).await?)),
        Err(_) => {
            let linked = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM \"user\" WHERE oauth::jsonb #>> '{oidc,sub}'=$1)",
            )
            .bind(sub)
            .fetch_one(&app.db)
            .await;
            if matches!(linked, Ok(false)) {
                app.canonical(Method::DELETE, &[&uid.to_string()], &access, None, 200)
                    .await?;
            }
            Err(problem(500, "Open WebUI 使用者同步失敗。"))
        }
    }
}
#[derive(Deserialize)]
pub(super) struct Edit {
    name: Option<String>,
    email: Option<String>,
    password: Option<String>,
    profile_image_url: Option<String>,
    role: Option<String>,
    group_id: Option<i32>,
}
async fn authorize_target(app: &App, h: &HeaderMap, id: &str) -> Api<(User, Value, String)> {
    let a = app.owner(h, true).await?;
    if Uuid::parse_str(id).is_err() {
        return Err(missing());
    }
    let target = target(app, id).await?;
    let access = oauth::access(app, &a, h).await?;
    Ok((a, target, access))
}
fn subject(v: &Value) -> Api<&str> {
    v["oauth"]["oidc"]["sub"]
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s && !matches!(*s, "." | ".."))
        .ok_or_else(|| problem(409, "使用者尚未連結 Keycloak。"))
}
pub(super) async fn update(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(v): Json<Edit>,
) -> Api<Json<Value>> {
    let (_, old, access) = authorize_target(&app, &h, &id).await?;
    let sub = subject(&old)?;
    let email = v.email.map(|s| s.to_lowercase());
    let mut payload = json!({});
    for (key, value) in [
        ("name", &v.name),
        ("email", &email),
        ("role", &v.role),
        ("password", &v.password),
    ] {
        if let Some(value) = value {
            payload[key] = json!(value);
        }
    }
    if let Some(group) = v.group_id {
        payload["group_id"] = json!(group)
    }
    let mut tx = app.db.begin().await.map_err(|_| offline())?;
    let target_exists: Option<String> = sqlx::query_scalar(
        "SELECT id FROM \"user\" WHERE id=$1 AND oauth::jsonb #>> '{oidc,sub}'=$2 FOR UPDATE",
    )
    .bind(&id)
    .bind(sub)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| offline())?;
    if target_exists.is_none() {
        return Err(missing());
    }
    if let Some(addr) = &email {
        sqlx::query("UPDATE auth SET email=$2 WHERE id=$1")
            .bind(&id)
            .bind(addr)
            .execute(&mut *tx)
            .await
            .map_err(|_| offline())?;
    }
    sqlx::query("UPDATE \"user\" SET name=coalesce($2,name),email=coalesce($3,email),role=coalesce($4,role),profile_image_url=coalesce($5,profile_image_url),updated_at=$6 WHERE id=$1")
        .bind(&id).bind(&v.name).bind(email).bind(&v.role).bind(v.profile_image_url.as_deref().map(|s|image(Some(s)))).bind(now()).execute(&mut *tx).await.map_err(|e|if e.as_database_error().is_some_and(|e|e.is_unique_violation()){problem(409,"電子郵件已存在。")}else{offline()})?;
    app.canonical(
        Method::PATCH,
        &["by-sub", sub],
        &access,
        Some(&payload),
        200,
    )
    .await?;
    tx.commit().await.map_err(|_| offline())?;
    Ok(Json(target(&app, &id).await?))
}
pub(super) async fn remove(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Api<Json<Value>> {
    let (a, old, access) = authorize_target(&app, &h, &id).await?;
    if a.id == id {
        return Err(problem(403, "不能刪除目前登入的管理員。"));
    }
    let first: Option<String> =
        sqlx::query_scalar("SELECT id FROM \"user\" ORDER BY created_at,id LIMIT 1")
            .fetch_optional(&app.db)
            .await
            .map_err(|_| offline())?;
    if first.as_deref() == Some(&id) {
        return Err(problem(403, "不能刪除主要管理員。"));
    }
    let sub = subject(&old)?;
    let remote = app
        .canonical(Method::DELETE, &["by-sub", sub], &access, None, 200)
        .await;
    if let Err(e) = remote {
        return Err(e);
    }
    // The raw WebUI host owns the full cascading cleanup of chats, group
    // memberships and related records. Forward only the verified operator session.
    let req = app.host_request(&h, Method::DELETE, &format!("/api/v1/users/{id}"))?;
    Ok(Json(
        reply(
            req.send().await.map_err(|_| offline())?,
            200,
            "Open WebUI 使用者刪除失敗。",
        )
        .await?,
    ))
}
