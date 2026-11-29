//! Account-management operations on authorized tenant and group members.
pub(crate) mod keycloak;
mod reviews;
use crate::{
    App, Error, err,
    identity::{
        directory::{admin, is_super, read_one},
        recovery::{address, hash_password, minimum},
    },
    internal,
};
use axum::{
    Json, Router,
    extract::{ConnectInfo, State},
    http::{HeaderMap, Uri},
    routing::{delete, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};
use std::net::SocketAddr;
use uuid::Uuid;

type Tx<'a> = Transaction<'a, Postgres>;
fn message(status: u16, text: &str) -> Error {
    err(status, json!(text))
}
fn conflict(e: sqlx::Error, status: u16, text: &str) -> Error {
    if e.as_database_error()
        .and_then(|e| e.code())
        .is_some_and(|c| c.starts_with("23"))
    {
        message(status, text)
    } else {
        internal()
    }
}
pub(crate) fn routes() -> Router<App> {
    Router::new()
        .merge(reviews::routes())
        .route("/add_user", post(create))
        .route("/delete_user", delete(mutate))
        .route("/admin_update_password", put(mutate))
        .route("/admin_update_password_userid", put(mutate))
        .route("/update_username", put(mutate))
        .route("/update_username_id", put(mutate))
        .route("/set_user_status", put(mutate))
        .route("/update_user_role", put(mutate))
        .route("/update_user_group", put(mutate))
        .route("/update_user_profile", put(mutate))
}
fn group(a: &Value, requested: Option<i32>, use_default: bool) -> Result<Option<i32>, Error> {
    if is_super(a) {
        return Ok(requested);
    }
    let own = a["group_id"]
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| message(403, "Admin without group"))?;
    match requested {
        None if use_default => Ok(Some(own)),
        None => Err(message(400, "group_id is required.")),
        Some(n) if n == own => Ok(Some(n)),
        _ => Err(message(403, "Cannot operate on other group")),
    }
}
fn role(a: &Value, value: &str) -> Result<(), Error> {
    if value == "super_admin" {
        return Err(message(403, "The super admin role is reserved."));
    }
    if value == "admin" && !is_super(a) {
        return Err(message(403, "Only super admin can assign admin role."));
    }
    Ok(())
}
fn protected(name: &str) -> Result<(), Error> {
    if name.eq_ignore_ascii_case("ChangDar") {
        return Err(message(403, "Cannot operate on super admin"));
    }
    Ok(())
}
fn tenant(a: &Value) -> Result<Uuid, Error> {
    a["tenant_id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(internal)
}
pub(super) async fn seed(tx: &mut Tx<'_>, group: i32, id: i32) -> Result<(), Error> {
    sqlx::query("INSERT INTO site_notification_preferences(user_id,site_id,is_enabled,updated_at) SELECT $1,site_id,true,now() FROM site_groups WHERE group_id=$2 ON CONFLICT(user_id,site_id) DO NOTHING")
        .bind(id).bind(group).execute(&mut **tx).await.map_err(|_|internal())?;
    Ok(())
}
#[derive(Deserialize)]
struct Profile {
    given_name: String,
    family_name: String,
    email: String,
    middle_name: Option<String>,
    mobile_number: Option<String>,
}
#[derive(Deserialize)]
struct New {
    username: String,
    password: String,
    #[serde(default = "default_role")]
    role: String,
    group_id: Option<i32>,
    profile: Option<Profile>,
    #[serde(default = "yes")]
    force_password_change: bool,
}
fn yes() -> bool {
    true
}
fn default_role() -> String {
    "user".to_owned()
}
async fn create(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(mut v): Json<New>,
) -> Result<Json<Value>, Error> {
    let a = admin(&app, &h, peer, false).await?;
    let group = group(&a, v.group_id, true)?;
    role(&a, &v.role)?;
    protected(&v.username)?;
    minimum(&v.password)?;
    if let Some(p) = &mut v.profile {
        p.email = address(&p.email)?;
    }
    let external = app.settings.external;
    if external && v.profile.is_none() {
        return Err(message(
            400,
            "A profile with email and name is required for Keycloak.",
        ));
    }
    let password = if external {
        "oauth_disabled:keycloak-managed".to_owned()
    } else {
        hash_password(v.password.clone()).await?
    };
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let map = |e| {
        if external {
            conflict(e, 409, "username_or_email_already_exists")
        } else {
            conflict(e, 400, "Username or e-mail already exists.")
        }
    };
    let id:i32=sqlx::query_scalar("INSERT INTO users(username,password_hash,role,group_id,tenant_id,status,created_at,updated_at) VALUES($1,$2,$3,$4,$5,'active',now(),now()) RETURNING id")
        .bind(&v.username).bind(password).bind(&v.role).bind(group).bind(tenant(&a)?).fetch_one(&mut *tx).await.map_err(map)?;
    if let Some(p) = &v.profile {
        sqlx::query("INSERT INTO user_profiles(user_id,family_name,middle_name,given_name,email,mobile_number,updated_at) VALUES($1,$2,$3,$4,$5,$6,now())").bind(id).bind(&p.family_name).bind(&p.middle_name).bind(&p.given_name).bind(&p.email).bind(&p.mobile_number).execute(&mut *tx).await.map_err(map)?;
    }
    if let Some(g) = group {
        seed(&mut tx, g, id).await?
    }
    let subject = if external {
        let p = v.profile.as_ref().unwrap();
        let subject =
            keycloak::create(&app, &v.username, p, &v.password, v.force_password_change).await?;
        let result=sqlx::query("INSERT INTO user_identities(user_id,provider,provider_user_id,email,email_verified,display_name,raw_email_is_private,updated_at) VALUES($1,$2,$3,$4,true,$5,false,now())")
            .bind(id).bind(keycloak::provider()).bind(&subject).bind(&p.email).bind(format!("{} {}",p.family_name,p.given_name).trim()).execute(&mut *tx).await;
        if let Err(e) = result {
            let _ = keycloak::delete(&app, &subject).await;
            return Err(map(e));
        }
        Some(subject)
    } else {
        None
    };
    if tx.commit().await.is_err() {
        if let Some(subject) = subject {
            // A lost COMMIT reply can mean the transaction succeeded. Only
            // compensate when a fresh read confirms the subject was not linked.
            let linked=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM user_identities WHERE provider=$1 AND provider_user_id=$2)").bind(keycloak::provider()).bind(&subject).fetch_one(&app.db).await;
            if matches!(linked, Ok(false)) {
                let _ = keycloak::delete(&app, &subject).await;
            }
        }
        return Err(internal());
    }
    Ok(Json(read_one(&app, id).await?))
}
#[derive(Deserialize, Default)]
struct Change {
    user_id: Option<i32>,
    username: Option<String>,
    old_username: Option<String>,
    new_username: Option<String>,
    new_password: Option<String>,
    new_role: Option<String>,
    status: Option<String>,
    new_group_id: Option<i32>,
    email: Option<String>,
    family_name: Option<String>,
    given_name: Option<String>,
    middle_name: Option<String>,
    mobile_number: Option<String>,
}
fn bad() -> Error {
    message(422, "invalid_user_management_request")
}
async fn mutate(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    uri: Uri,
    Json(v): Json<Change>,
) -> Result<Json<Value>, Error> {
    let a = admin(&app, &h, peer, false).await?;
    let path = uri.path();
    let (uid, name) = match path {
        "/admin_update_password" => (None, Some(v.username.as_deref().ok_or_else(bad)?)),
        "/update_username" => (None, Some(v.old_username.as_deref().ok_or_else(bad)?)),
        _ => (Some(v.user_id.ok_or_else(bad)?), None),
    };
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let row=sqlx::query("SELECT id,username,role,group_id,tenant_id FROM users WHERE id=$1 OR username=$2 FOR UPDATE").bind(uid).bind(name).fetch_optional(&mut *tx).await.map_err(|_|internal())?.ok_or_else(||message(404,"User not found."))?;
    let id: i32 = row.get("id");
    let old: String = row.get("username");
    protected(&old)?;
    if !is_super(&a) {
        group(&a, None, true)?;
        if row.get::<String, _>("role") == "admin" {
            return Err(message(
                403,
                "Only super admin can manage administrator accounts.",
            ));
        }
        if row.get::<Uuid, _>("tenant_id") != tenant(&a)? {
            return Err(message(403, "Cannot manage users in another tenant."));
        }
        if row.get::<Option<i32>, _>("group_id").map(i64::from) != a["group_id"].as_i64() {
            return Err(message(403, "Cannot manage users outside your group."));
        }
    }
    let external = app.settings.external;
    let msg = match path {
        "/delete_user" => {
            if external {
                let sub = keycloak::subject(&app, &mut tx, id, &old).await?;
                keycloak::delete(&app, &sub).await?;
            }
            sqlx::query("DELETE FROM users WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|_| internal())?;
            "User deleted successfully."
        }
        "/admin_update_password" | "/admin_update_password_userid" => {
            let pass = v.new_password.ok_or_else(bad)?;
            minimum(&pass)?;
            if external {
                let sub = keycloak::subject(&app, &mut tx, id, &old).await?;
                keycloak::password(&app, &sub, &pass, true).await?;
            } else {
                let hash = hash_password(pass).await?;
                sqlx::query("UPDATE users SET password_hash=$2,updated_at=now() WHERE id=$1")
                    .bind(id)
                    .bind(hash)
                    .execute(&mut *tx)
                    .await
                    .map_err(|_| internal())?;
            }
            if uid.is_some() {
                "Password updated successfully by user ID."
            } else {
                "Password updated successfully."
            }
        }
        "/update_username" | "/update_username_id" => {
            let name = v.new_username.ok_or_else(bad)?;
            protected(&name)?;
            let sub = if external {
                Some(keycloak::subject(&app, &mut tx, id, &old).await?)
            } else {
                None
            };
            sqlx::query("UPDATE users SET username=$2,updated_at=now() WHERE id=$1")
                .bind(id)
                .bind(&name)
                .execute(&mut *tx)
                .await
                .map_err(|e| conflict(e, 400, "Username already exists."))?;
            if let Some(sub) = sub {
                keycloak::update(&app, &sub, json!({"username":name})).await?;
            }
            "Username updated successfully."
        }
        "/set_user_status" => {
            let status = v.status.ok_or_else(bad)?;
            if !matches!(
                status.as_str(),
                "active" | "email_unverified" | "pending_admin_approval" | "rejected" | "suspended"
            ) {
                return Err(bad());
            }
            if external {
                let sub = keycloak::subject(&app, &mut tx, id, &old).await?;
                keycloak::update(&app, &sub, json!({"enabled":status=="active"})).await?;
            }
            sqlx::query("UPDATE users SET status=$2,updated_at=now() WHERE id=$1")
                .bind(id)
                .bind(status)
                .execute(&mut *tx)
                .await
                .map_err(|_| internal())?;
            "User status updated successfully."
        }
        "/update_user_role" => {
            let new = v.new_role.ok_or_else(bad)?;
            role(&a, &new)?;
            sqlx::query("UPDATE users SET role=$2,updated_at=now() WHERE id=$1")
                .bind(id)
                .bind(new)
                .execute(&mut *tx)
                .await
                .map_err(|_| internal())?;
            "User role updated successfully."
        }
        "/update_user_group" => {
            let new = group(&a, v.new_group_id, false)?
                .ok_or_else(|| message(400, "group_id is required."))?;
            sqlx::query("SELECT id FROM group_info WHERE id=$1 FOR KEY SHARE")
                .bind(new)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|_| internal())?
                .ok_or_else(|| message(404, "Group not found."))?;
            sqlx::query("UPDATE users SET group_id=$2,updated_at=now() WHERE id=$1")
                .bind(id)
                .bind(new)
                .execute(&mut *tx)
                .await
                .map_err(|_| internal())?;
            "User group updated successfully."
        }
        "/update_user_profile" => {
            let email = v.email.as_deref().map(address).transpose()?;
            let res=sqlx::query("UPDATE user_profiles SET family_name=coalesce($2,family_name),middle_name=coalesce($3,middle_name),given_name=coalesce($4,given_name),email=coalesce($5,email),mobile_number=coalesce($6,mobile_number),updated_at=now() WHERE user_id=$1")
               .bind(id).bind(&v.family_name).bind(&v.middle_name).bind(&v.given_name).bind(&email).bind(&v.mobile_number).execute(&mut *tx).await.map_err(|e|conflict(e,400,"Duplicate email or mobile number."))?;
            if res.rows_affected() == 0 {
                return Err(message(404, "Profile not found."));
            }
            if external {
                let mut remote = json!({});
                for (name, value) in [
                    ("email", email),
                    ("firstName", v.given_name),
                    ("lastName", v.family_name),
                ] {
                    if let Some(text) = value {
                        remote[name] = json!(text);
                    }
                }
                if !remote.as_object().unwrap().is_empty() {
                    let sub = keycloak::subject(&app, &mut tx, id, &old).await?;
                    keycloak::update(&app, &sub, remote).await?;
                }
            }
            "User profile updated successfully."
        }
        _ => return Err(bad()),
    };
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(json!({"message":msg})))
}
