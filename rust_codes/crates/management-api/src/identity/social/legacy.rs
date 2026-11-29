//! One-use password migration bridge for the local Keycloak authenticator.
use super::*;
use argon2::{Argon2, PasswordHash, PasswordVerifier};
use axum::{body::Bytes, extract::OriginalUri};
use hmac::{Hmac, Mac};
use redis::AsyncCommands;
use sha2::Sha256;
use std::collections::BTreeMap;
use subtle::ConstantTimeEq;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/auth/legacy-password/keycloak/verify", post(handle))
        .route("/auth/legacy-password/keycloak/complete", post(handle))
}
fn absent(status: u16) -> Error {
    err(status, json!("not_found"))
}
fn authenticate(app: &App, h: &HeaderMap, peer: SocketAddr, body: &[u8]) -> Result<(), Error> {
    let fail = || absent(401);
    if !app.settings.legacy_migrate {
        return Err(absent(404));
    }
    if !peer.ip().is_loopback()
        || h.contains_key("x-forwarded-proto")
        || h.contains_key("x-forwarded-for")
        || h.contains_key("forwarded")
    {
        return Err(absent(403));
    }
    let stamp = h
        .get("x-visionnaire-timestamp")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(fail)?;
    let timestamp = stamp.parse::<u64>().map_err(|_| fail())?;
    if !stamp.bytes().all(|v| v.is_ascii_digit())
        || crate::registry::now().abs_diff(timestamp) > 30
        || body.is_empty()
        || body.len() > 16384
    {
        return Err(fail());
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(app.settings.native.key.as_bytes())
        .map_err(|_| internal())?;
    mac.update(b"visionnaire:legacy-password-migration:v1.");
    mac.update(stamp.as_bytes());
    mac.update(b".");
    mac.update(body);
    let expected = format!("{:x}", mac.finalize().into_bytes());
    let valid = h
        .get("x-visionnaire-legacy-signature")
        .is_some_and(|v| bool::from(expected.as_bytes().ct_eq(v.as_bytes())));
    if !valid {
        return Err(fail());
    }
    Ok(())
}
async fn handle(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    OriginalUri(uri): OriginalUri,
    h: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, Error> {
    authenticate(&app, &h, peer, &body)?;
    let bad = || absent(401);
    let p: BTreeMap<String, String> = serde_json::from_slice(&body).map_err(|_| bad())?;
    let subject = p
        .get("keycloak_subject")
        .filter(|v| transactions::valid_subject(v))
        .ok_or_else(bad)?;
    if p.len() != 2 {
        return Err(bad());
    }
    let mut con = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| internal())?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let (id,hash):(i32,String)=sqlx::query_as("SELECT u.id,u.password_hash FROM users u JOIN user_identities i ON i.user_id=u.id WHERE u.status='active' AND i.provider=$1 AND i.provider_user_id=$2 FOR UPDATE OF u")
        .bind(opt("OIDC_IDENTITY_PROVIDER","keycloak")).bind(subject).fetch_optional(&mut *tx).await.map_err(|_|internal())?.ok_or_else(bad)?;
    if uri.path().ends_with("/verify") {
        let pass = p
            .get("password")
            .filter(|v| !v.is_empty() && v.len() <= 1024)
            .ok_or_else(bad)?
            .clone();
        let valid = tokio::task::spawn_blocking(move || {
            PasswordHash::new(&hash).is_ok_and(|encoded| {
                Argon2::default()
                    .verify_password(pass.as_bytes(), &encoded)
                    .is_ok()
            })
        })
        .await
        .map_err(|_| internal())?;
        if !valid {
            return Err(bad());
        }
        let token = transactions::issue();
        let key = format!("legacy-password-migration:{}", crate::digest(&token));
        let ttl = app.settings.legacy_ttl;
        let record = json!({"kind":"legacy-password-migration","keycloak_subject":subject,"local_user_id":id});
        let _: () = con
            .set_ex(key, record.to_string(), ttl)
            .await
            .map_err(|_| internal())?;
        return Ok(Json(json!({"migration_token":token,"expires_in":ttl})));
    }
    let token = p
        .get("migration_token")
        .filter(|t| transactions::alphabet(t))
        .ok_or_else(bad)?;
    let key = format!("legacy-password-migration:{}", crate::digest(token));
    let raw: Option<String> = redis::cmd("GETDEL")
        .arg(key)
        .query_async(&mut con)
        .await
        .map_err(|_| internal())?;
    let value: Value = raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .ok_or_else(bad)?;
    if value["kind"] != "legacy-password-migration"
        || value["keycloak_subject"] != subject.as_str()
        || value["local_user_id"] != id
    {
        return Err(bad());
    }
    if !hash.starts_with("oauth_disabled:") {
        sqlx::query("UPDATE users SET password_hash='oauth_disabled:legacy-password-migrated', updated_at=now() WHERE id=$1 AND password_hash=$2").bind(id).bind(hash).execute(&mut *tx).await.map_err(|_|internal())?;
    }
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(json!({"status":"completed"})))
}
