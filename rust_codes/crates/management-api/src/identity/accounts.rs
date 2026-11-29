//! Local signup consent and authenticated password changes.
use super::{directory, local, recovery};
use crate::{App, Error, bff, err, internal};
use argon2::{Argon2, PasswordHash, PasswordVerifier};
use axum::{
    Json, Router,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    routing::{post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use uuid::Uuid;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/signup", post(signup))
        .route("/update_my_password", put(change))
}
#[derive(Deserialize)]
struct Profile {
    family_name: String,
    middle_name: Option<String>,
    given_name: String,
    email: String,
    mobile_number: Option<String>,
}
#[derive(Deserialize)]
struct Signup {
    username: String,
    password: String,
    profile: Profile,
    #[serde(flatten)]
    consent: Consent,
}
#[derive(Default, Deserialize)]
pub(crate) struct Consent {
    #[serde(default)]
    accepted_terms: bool,
    #[serde(default)]
    notification_consent: bool,
    #[serde(default)]
    ai_terms_accepted: bool,
    terms_version: Option<String>,
    privacy_version: Option<String>,
    ai_terms_version: Option<String>,
}
fn constraint(e: sqlx::Error) -> Error {
    if e.as_database_error()
        .and_then(|db| db.code())
        .is_some_and(|code| code == "23505")
    {
        err(400, json!("Username or e-mail already exists."))
    } else {
        internal()
    }
}
async fn signup(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<Signup>,
) -> Result<(StatusCode, Json<Value>), Error> {
    recovery::require_local(&app)?;
    let (binding, _) = bff::binding(&app, &headers, peer).await?;
    let profile = input.profile;
    let email = recovery::address(&profile.email)?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    validate_consent(&mut tx, &input.consent).await?;
    recovery::minimum(&input.password)?;
    let hash = recovery::hash_password(input.password).await?;
    let tenant = binding["tenant_id"]
        .as_str()
        .and_then(|s| s.parse::<Uuid>().ok())
        .ok_or_else(internal)?;
    let id:i32=sqlx::query_scalar("INSERT INTO users(username,password_hash,role,status,tenant_id,created_at,updated_at) VALUES($1,$2,'user','email_unverified',$3,now(),now()) RETURNING id")
        .bind(input.username).bind(hash).bind(tenant).fetch_one(&mut *tx).await.map_err(constraint)?;
    sqlx::query("INSERT INTO user_profiles(user_id,family_name,middle_name,given_name,email,mobile_number,updated_at) VALUES($1,$2,$3,$4,$5,$6,now())")
        .bind(id).bind(profile.family_name).bind(profile.middle_name).bind(profile.given_name).bind(&email).bind(profile.mobile_number).execute(&mut *tx).await.map_err(constraint)?;
    store_consent(
        &mut tx,
        id,
        &input.consent,
        Some(&headers),
        crate::client_ip(&headers, peer),
    )
    .await?;
    tx.commit().await.map_err(|_| internal())?;
    recovery::signup_email(&app, email).await?;
    Ok((
        StatusCode::CREATED,
        Json(directory::read_one(&app, id).await?),
    ))
}
#[derive(Deserialize)]
struct Change {
    old_password: String,
    new_password: String,
}
async fn change(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(payload): Json<Change>,
) -> Result<Json<Value>, Error> {
    let actor = local::actor(&app, &headers, peer).await?;
    recovery::require_local(&app)?;
    let id = actor["id"]
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(internal)?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let (encoded,email):(String,Option<String>)=sqlx::query_as("SELECT u.password_hash,p.email FROM users u LEFT JOIN user_profiles p ON p.user_id=u.id WHERE u.id=$1 AND u.status='active' FOR UPDATE OF u").bind(id).fetch_optional(&mut *tx).await.map_err(|_|internal())?.ok_or_else(||err(401,json!("invalid_user")))?;
    let ok = tokio::task::spawn_blocking(move || {
        PasswordHash::new(&encoded).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(payload.old_password.as_bytes(), &hash)
                .is_ok()
        })
    })
    .await
    .map_err(|_| internal())?;
    if !ok {
        return Err(err(401, json!("Old password incorrect.")));
    }
    recovery::minimum(&payload.new_password)?;
    let hash = recovery::hash_password(payload.new_password).await?;
    sqlx::query("UPDATE users SET password_hash=$2,updated_at=now() WHERE id=$1")
        .bind(id)
        .bind(hash)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    // A consumed account action durably schedules the same idempotent revocation as a reset.
    let action = crate::digest(&Uuid::new_v4().to_string());
    sqlx::query("INSERT INTO account_action_tokens(token_hash,user_id,purpose,email,expires_at,consumed_at,delivery,revocation_pending) VALUES($1,$2,'reset_password',$3,now(),now(),'prepared',true)")
        .bind(&action).bind(id).bind(email.unwrap_or_default()).execute(&mut *tx).await.map_err(|_|internal())?;
    tx.commit().await.map_err(|_| internal())?;
    recovery::drain(&app, Some(&action))
        .await
        .map_err(|_| err(503, json!("session_store_unavailable")))?;
    Ok(Json(
        json!({"message":"Password changed successfully, please log in again."}),
    ))
}

pub(crate) async fn validate_consent(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: &Consent,
) -> Result<(), Error> {
    for (required, field) in [
        (input.accepted_terms, "accepted_terms"),
        (input.notification_consent, "notification_consent"),
        (input.ai_terms_accepted, "ai_terms_accepted"),
    ] {
        if !required {
            return Err(err(400, json!(format!("{field} is required."))));
        }
    }
    let docs = crate::identity::legal::lookup(tx, "zh-TW").await?;
    let mut mismatches = serde_json::Map::new();
    for (kind, submitted) in [
        ("terms", &input.terms_version),
        ("privacy", &input.privacy_version),
        ("ai_terms", &input.ai_terms_version),
    ] {
        if docs[kind]["version"].as_str() != submitted.as_deref() {
            mismatches.insert(
                format!("{kind}_version"),
                json!({"expected":docs[kind]["version"],"submitted":submitted}),
            );
        }
    }
    if !mismatches.is_empty() {
        return Err(err(
            400,
            json!({"code":"legal_version_mismatch","mismatches":mismatches}),
        ));
    }
    Ok(())
}
pub(crate) async fn store_consent(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: i32,
    input: &Consent,
    headers: Option<&HeaderMap>,
    ip: Option<std::net::IpAddr>,
) -> Result<(), Error> {
    let ua = headers
        .and_then(|h| h.get("user-agent"))
        .and_then(|h| h.to_str().ok())
        .map(|s| s.chars().take(255).collect::<String>());
    sqlx::query("INSERT INTO user_consents(user_id,terms_version,privacy_version,ai_terms_version,accepted_terms,notification_consent,ai_terms_accepted,accepted_at,ai_terms_accepted_at,notification_consent_at,ip_address,user_agent) VALUES($1,$2,$3,$4,true,true,true,now(),now(),now(),$5,$6)")
        .bind(id).bind(&input.terms_version).bind(&input.privacy_version).bind(&input.ai_terms_version).bind(ip.map(|a|a.to_string())).bind(ua).execute(&mut **tx).await.map_err(|_|internal())?;
    Ok(())
}
