use super::{App, Error, digest, err};
use axum::{
    Json,
    extract::{ConnectInfo, Path, State},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signer, SigningKey, pkcs8::DecodePrivateKey};
use hmac::{Hmac, Mac};
use redis::aio::MultiplexedConnection;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::Row;
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn unavailable() -> Error {
    err(503, json!({"code":"enrollment_unavailable"}))
}
fn signing_error() -> Error {
    err(503, json!({"code":"registry_signing_unavailable"}))
}
pub fn canonical(raw: &str, path: &str) -> Option<String> {
    let u = url::Url::parse(raw).ok()?;
    if u.scheme() != "https"
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || u.path() != path
    {
        return None;
    }
    let host = u.host_str()?.trim_end_matches('.');
    Some(format!(
        "https://{host}{}{path}",
        u.port().map(|n| format!(":{n}")).unwrap_or_default()
    ))
}

pub async fn document(State(app): State<App>, Path(id): Path<Uuid>) -> Result<Json<Value>, Error> {
    let row=sqlx::query("SELECT d.tenant_id,d.api_base_url,d.config_revision,d.status AS deployment_status,t.status AS tenant_status FROM deployments d JOIN tenants t ON t.id=d.tenant_id WHERE d.id=$1")
        .bind(id).fetch_optional(&app.db).await.map_err(|_|signing_error())?.ok_or_else(||err(404,json!({"code":"deployment_not_found"})))?;
    let deployment: &str = row
        .try_get("deployment_status")
        .map_err(|_| signing_error())?;
    let tenant: &str = row.try_get("tenant_status").map_err(|_| signing_error())?;
    if deployment != "active" || tenant != "active" {
        return Err(err(410, json!({"code":"deployment_revoked"})));
    }
    let api: String = row.try_get("api_base_url").map_err(|_| signing_error())?;
    let revision: i32 = row
        .try_get("config_revision")
        .map_err(|_| signing_error())?;
    let key_id = &app.settings.key_id;
    if canonical(&api, &app.settings.base_path).as_ref() != Some(&api)
        || revision < 1
        || key_id.is_empty()
        || key_id.len() > 256
        || !key_id.as_bytes()[0].is_ascii_alphanumeric()
        || !key_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err(signing_error());
    }
    let tenant_id: Uuid = row.try_get("tenant_id").map_err(|_| signing_error())?;
    let issued = now();
    let mut payload = BTreeMap::from([
        ("api_base_url", json!(api)),
        ("config_revision", json!(revision)),
        ("deployment_id", json!(id)),
        ("expires_at", json!(issued + app.settings.registry_ttl)),
        ("issued_at", json!(issued)),
        ("schema_version", json!(1)),
        ("tenant_id", json!(tenant_id)),
    ]);
    let key = SigningKey::from_pkcs8_pem(&app.settings.registry_key.trim().replace("\\n", "\n"))
        .map_err(|_| signing_error())?;
    let signature = key.sign(&serde_json::to_vec(&payload).map_err(|_| signing_error())?);
    payload.insert("key_id", json!(key_id));
    payload.insert(
        "signature",
        json!(URL_SAFE_NO_PAD.encode(signature.to_bytes())),
    );
    Ok(Json(json!(payload)))
}
pub const WINDOW: &str = "local count=redis.call('INCR',KEYS[1]); local ttl=redis.call('TTL',KEYS[1]); if ttl<0 then redis.call('EXPIRE',KEYS[1],ARGV[1]); ttl=tonumber(ARGV[1]) end; return {count,ttl}";
pub async fn window(
    conn: &mut MultiplexedConnection,
    key: String,
    seconds: u64,
) -> redis::RedisResult<(u64, u64)> {
    redis::Script::new(WINDOW)
        .key(key)
        .arg(seconds)
        .invoke_async(conn)
        .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exchange {
    enrollment_code: String,
}
pub async fn exchange(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Exchange>,
) -> Result<Json<Value>, Error> {
    let code = body.enrollment_code;
    if !(16..=512).contains(&code.len())
        || !code
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
    {
        return Err(err(
            422,
            json!([{"loc":["body","enrollment_code"],"msg":"Invalid enrollment code","type":"value_error"}]),
        ));
    }
    if app.settings.pepper.len() < 32 {
        return Err(unavailable());
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(app.settings.pepper.as_bytes())
        .map_err(|_| unavailable())?;
    mac.update(code.as_bytes());
    let hash = format!("{:x}", mac.finalize().into_bytes());
    let mut conn = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| unavailable())?;
    let mut pipe = redis::pipe();
    for (scope, id) in [
        (
            "ip",
            crate::client_ip(&headers, peer)
                .unwrap_or(peer.ip())
                .to_string(),
        ),
        ("code", hash.clone()),
    ] {
        pipe.cmd("EVAL")
            .arg(WINDOW)
            .arg(1)
            .arg(format!(
                "construction-hazard-detection:deployment-enrollment:{scope}:{}",
                digest(&id)
            ))
            .arg(app.settings.window);
    }
    let counters: Vec<(u64, u64)> = pipe
        .query_async(&mut conn)
        .await
        .map_err(|_| unavailable())?;
    if let Some((_, ttl)) = counters
        .into_iter()
        .find(|(n, _)| *n > app.settings.max_attempts)
    {
        let mut limit = err(429, json!({"code":"enrollment_rate_limited"}));
        limit.2 = Some(ttl.max(1));
        return Err(limit);
    }
    let mut tx = app.db.begin().await.map_err(|_| unavailable())?;
    let row:Option<(Uuid,bool)>=sqlx::query_as("SELECT deployment_id,redeemed_at IS NULL AND revoked_at IS NULL AND expires_at>clock_timestamp() FROM deployment_enrollment_codes WHERE code_verifier_hash=$1 FOR UPDATE")
        .bind(&hash).fetch_optional(&mut *tx).await.map_err(|_|unavailable())?;
    let (id, ready) = row.ok_or_else(|| err(403, json!({"code":"invalid_enrollment_code"})))?;
    let gone = || err(410, json!({"code":"enrollment_unavailable_or_expired"}));
    if !ready {
        return Err(gone());
    }
    sqlx::query("SELECT d.id FROM deployments d JOIN tenants t ON t.id=d.tenant_id WHERE d.id=$1 AND d.status='active' AND t.status='active' FOR UPDATE OF d,t")
        .bind(id).fetch_optional(&mut *tx).await.map_err(|_|unavailable())?.ok_or_else(gone)?;
    let result=sqlx::query("UPDATE deployment_enrollment_codes SET redeemed_at=clock_timestamp() WHERE code_verifier_hash=$1 AND expires_at>clock_timestamp()")
        .bind(hash).execute(&mut *tx).await.map_err(|_|unavailable())?;
    if result.rows_affected() != 1 {
        return Err(gone());
    }
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(Json(json!({"deployment_id":id})))
}
