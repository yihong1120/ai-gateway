//! Short-lived, single-use native social exchanges; Keycloak remains the token issuer.
use super::*;
use crate::{
    digest,
    registry::{now, window},
    settings::{flag, number},
};
use axum::{body::Bytes, extract::OriginalUri};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use rand::{RngCore, rngs::OsRng};
use redis::AsyncCommands;
use sha2::Sha256;
use std::collections::BTreeMap;
use subtle::ConstantTimeEq;
use url::Url;

pub(crate) struct Options {
    enabled: bool,
    clients: BTreeMap<String, Vec<String>>,
    pub(super) key: String,
    ttl: u64,
    links: u64,
    max_age: u64,
}
impl Options {
    pub(crate) fn load() -> Result<Self, ()> {
        let enabled = flag("NATIVE_SOCIAL_EXCHANGE_ENABLED", false)?;
        let key = opt("NATIVE_SOCIAL_EXCHANGE_SHARED_SECRET", "")
            .trim()
            .to_string();
        let clients: BTreeMap<String, Vec<String>> = if enabled {
            if key.chars().count() < 32 {
                return Err(());
            }
            let c: BTreeMap<String, Vec<String>> = serde_json::from_str(&opt(
                "NATIVE_SOCIAL_ALLOWED_CLIENTS_JSON",
                r#"{"visionnaire-mobile":["com.changdar.visionnaire:/oauthredirect"]}"#,
            ))
            .map_err(|_| ())?;
            if c.is_empty() {
                return Err(());
            }
            for (id, urls) in &c {
                if id.is_empty()
                    || id.len() > 128
                    || !id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                    || urls.is_empty()
                {
                    return Err(());
                }
                for raw in urls {
                    let u = Url::parse(raw).map_err(|_| ())?;
                    if raw.contains('*')
                        || matches!(u.scheme(), "file" | "data" | "javascript")
                        || u.cannot_be_a_base()
                        || u.fragment().is_some()
                        || !u.username().is_empty()
                        || u.password().is_some()
                    {
                        return Err(());
                    }
                }
            }
            c
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            enabled,
            key,
            clients,
            ttl: number("NATIVE_SOCIAL_EXCHANGE_TTL_SECONDS", 90, 30, 300)?,
            links: number("NATIVE_SOCIAL_LINK_TTL_SECONDS", 120, 30, 300)?,
            max_age: number("NATIVE_SOCIAL_LINK_MAX_AUTH_AGE_SECONDS", 300, 60, 900)?,
        })
    }
    fn active(&self) -> Result<(), Error> {
        if self.enabled {
            Ok(())
        } else {
            Err(err(404, json!("native_social_exchange_not_enabled")))
        }
    }
}
pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/auth/native-social/exchanges", post(begin))
        .route("/auth/native-social/exchanges/complete", post(complete))
        .route("/auth/native-social/keycloak/redeem", post(redeem))
        .route("/auth/native-social/links", post(begin_link))
        .route("/auth/native-social/links/complete", post(finish_link))
        .route(
            "/auth/native-social/email-link-confirmations/complete",
            post(finish_link),
        )
}
pub(super) fn issue() -> String {
    let mut r = [0; 32];
    OsRng.fill_bytes(&mut r);
    URL_SAFE_NO_PAD.encode(r)
}
fn key(id: &str) -> String {
    format!("native-social:transaction:{}", digest(id))
}
fn expired() -> Error {
    err(401, json!("native_social_exchange_expired"))
}
fn invalid() -> Error {
    err(401, json!("native_social_exchange_invalid"))
}
fn link_expired() -> Error {
    err(401, json!("native_social_link_expired"))
}
fn validation() -> Error {
    err(422, json!("invalid native social request"))
}
pub(super) fn alphabet(s: &str) -> bool {
    (43..=128).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}
async fn save(app: &App, id: &str, data: Value, ttl: u64) -> Result<(), Error> {
    let mut conn = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| internal())?;
    conn.set_ex(key(id), data.to_string(), ttl)
        .await
        .map_err(|_| internal())
}
async fn take(app: &App, id: &str, kind: &str) -> Result<Value, Error> {
    if !alphabet(id) {
        return Err(expired());
    }
    let mut conn = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| internal())?;
    let raw: Option<String> = redis::cmd("GETDEL")
        .arg(key(id))
        .query_async(&mut conn)
        .await
        .map_err(|_| internal())?;
    let rec: Value = raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .ok_or_else(expired)?;
    if rec["kind"] != kind {
        return Err(if kind.contains("link") {
            link_expired()
        } else if kind == "login-redeem" {
            invalid()
        } else {
            expired()
        });
    }
    Ok(rec)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Begin {
    provider: String,
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    code_challenge_method: String,
    state: String,
}
fn provider(s: &str) -> Result<&str, Error> {
    if matches!(s, "apple" | "google") {
        Ok(s)
    } else {
        Err(validation())
    }
}
async fn begin(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<Begin>,
) -> Result<Json<Value>, Error> {
    let o = &app.settings.native;
    o.active()?;
    provider(&b.provider)?;
    if b.state.is_empty()
        || b.state.len() > 2048
        || !alphabet(&b.code_challenge)
        || b.code_challenge_method != "S256"
    {
        return Err(validation());
    }
    if !o
        .clients
        .get(&b.client_id)
        .is_some_and(|v| v.contains(&b.redirect_uri))
    {
        return Err(err(400, json!("invalid_oidc_client")));
    }
    let mut conn = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| internal())?;
    let ip = crate::client_ip(&h, peer)
        .map(|v| v.to_string())
        .unwrap_or_else(|| "unknown".into());
    let (n, ttl) = window(
        &mut conn,
        format!("native-social:begin-rate:{}", digest(&ip)),
        300,
    )
    .await
    .map_err(|_| internal())?;
    if n > 20 {
        let mut error = err(429, json!("native_social_exchange_rate_limited"));
        error.2 = Some(ttl.max(1));
        return Err(error);
    }
    let id = issue();
    let nonce = issue();
    save(&app,&id,json!({"kind":"login-begin","provider":b.provider,"nonce":nonce,"client_id":b.client_id,"redirect_uri":b.redirect_uri,"code_challenge":b.code_challenge,"state":b.state}),o.ttl).await?;
    Ok(Json(
        json!({"transaction_id":id,"nonce":nonce,"expires_in":o.ttl}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    transaction_id: String,
    id_token: Option<String>,
    authorization_code: Option<String>,
}
async fn proof(app: &App, r: &Value, c: &Credential) -> Result<Value, Error> {
    let bad = || err(401, json!("invalid_provider_credential"));
    let k = provider(text(r, "provider").ok_or_else(expired)?)?;
    let nonce = text(r, "nonce").ok_or_else(expired)?;
    if c.id_token
        .as_ref()
        .is_some_and(|t| t.is_empty() || t.len() > 16384)
        || c.authorization_code
            .as_ref()
            .is_some_and(|t| t.is_empty() || t.len() > 4096)
    {
        return Err(validation());
    }
    if k == "google" && (c.id_token.is_none() || c.authorization_code.is_some())
        || k == "apple" && c.authorization_code.is_none()
    {
        return Err(bad());
    }
    let claims = app
        .settings
        .social
        .native_credential(
            app,
            k,
            c.id_token.as_deref(),
            c.authorization_code.as_deref(),
            nonce,
        )
        .await?;
    if text(&claims, "sub").is_none_or(|s| s.len() > 512) {
        return Err(bad());
    }
    Ok(claims)
}
pub(super) fn valid_subject(s: &str) -> bool {
    (1..=255).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}
async fn complete(State(app): State<App>, Json(c): Json<Credential>) -> Result<Json<Value>, Error> {
    let o = &app.settings.native;
    o.active()?;
    let r = take(&app, &c.transaction_id, "login-begin").await?;
    let claims = proof(&app, &r, &c).await?;
    let k = text(&r, "provider").ok_or_else(expired)?;
    let sub = text(&claims, "sub").ok_or_else(invalid)?;
    let enc = URL_SAFE_NO_PAD.encode(sub);
    if claims["email_verified"] == true
        && let Some(email) = text(&claims, "email")
    {
        let candidates:Vec<(i32,String)>=sqlx::query_as("SELECT u.id,i.provider_user_id FROM users u JOIN user_profiles p ON p.user_id=u.id JOIN user_identities i ON i.user_id=u.id WHERE p.email=$1 AND u.status='active' AND u.email_verified_at IS NOT NULL AND i.provider=$2 AND NOT EXISTS(SELECT 1 FROM user_identities WHERE provider=$3 AND provider_user_id=$4) LIMIT 2")
            .bind(email.to_lowercase()).bind(opt("OIDC_IDENTITY_PROVIDER","keycloak")).bind(k).bind(sub).fetch_all(&app.db).await.map_err(|_|internal())?;
        if let [(id, subject)] = candidates.as_slice()
            && valid_subject(subject)
        {
            let pending = issue();
            save(&app,&pending,json!({"kind":"email-link-confirmation","provider":k,"provider_subject_b64":enc,"local_user_id":id,"keycloak_subject":subject}),o.links).await?;
            return Err(err(
                409,
                json!({"code":"account_link_required","link_transaction_id":pending,"expires_in":o.links}),
            ));
        }
    }
    let mut url = Url::parse(&opt("OIDC_ISSUER_URL", "")).map_err(|_| internal())?;
    url.path_segments_mut()
        .map_err(|_| internal())?
        .pop_if_empty()
        .extend(["protocol", "openid-connect", "auth"]);
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("code_challenge_method", "S256")
        .append_pair("native_social_exchange", &c.transaction_id);
    let mut next = json!({"kind":"login-redeem","provider":k,"provider_subject_b64":enc});
    for field in ["client_id", "redirect_uri", "code_challenge", "state"] {
        let v = text(&r, field).ok_or_else(expired)?;
        url.query_pairs_mut().append_pair(field, v);
        if field != "state" {
            next[field] = json!(v)
        }
    }
    save(&app, &c.transaction_id, next, o.ttl).await?;
    Ok(Json(
        json!({"authorization_url":url.to_string(),"expires_in":o.ttl}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Redeem {
    transaction_id: String,
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
}
fn verified_internal(app: &App, h: &HeaderMap, peer: SocketAddr, body: &[u8]) -> Result<(), Error> {
    if !peer.ip().is_loopback()
        || h.contains_key("forwarded")
        || h.contains_key("x-forwarded-for")
        || h.contains_key("x-forwarded-proto")
    {
        return Err(err(403, json!("native_social_exchange_forbidden")));
    }
    let stamp = h
        .get("x-visionnaire-timestamp")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(invalid)?;
    let t = stamp.parse::<u64>().map_err(|_| invalid())?;
    if !stamp.bytes().all(|v| v.is_ascii_digit()) || now().abs_diff(t) > 30 {
        return Err(invalid());
    }
    let signature = h
        .get("x-visionnaire-signature")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())
        .ok_or_else(invalid)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(app.settings.native.key.as_bytes())
        .map_err(|_| internal())?;
    mac.update(stamp.as_bytes());
    mac.update(b".");
    mac.update(body);
    mac.verify_slice(&signature).map_err(|_| invalid())
}
async fn redeem(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, Error> {
    app.settings.native.active()?;
    verified_internal(&app, &h, peer, &body)?;
    let b: Redeem = serde_json::from_slice(&body).map_err(|_| invalid())?;
    let r = take(&app, &b.transaction_id, "login-redeem").await?;
    for (k, v) in [
        ("client_id", b.client_id),
        ("redirect_uri", b.redirect_uri),
        ("code_challenge", b.code_challenge),
    ] {
        if v.is_empty()
            || !bool::from(
                text(&r, k)
                    .ok_or_else(invalid)?
                    .as_bytes()
                    .ct_eq(v.as_bytes()),
            )
        {
            return Err(invalid());
        }
    }
    decoded(&r)?;
    Ok(Json(
        json!({"provider":provider(text(&r,"provider").ok_or_else(invalid)?)?,"provider_subject_b64":r["provider_subject_b64"]}),
    ))
}
fn decoded(r: &Value) -> Result<String, Error> {
    URL_SAFE_NO_PAD
        .decode(text(r, "provider_subject_b64").ok_or_else(invalid)?)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .filter(|s| !s.is_empty() && s.len() <= 512)
        .ok_or_else(invalid)
}
async fn recent(app: &App, h: &HeaderMap, peer: SocketAddr) -> Result<(i32, Value), Error> {
    let user = local::actor(app, h, peer).await?;
    let fail = || err(401, json!("keycloak_reauthentication_required"));
    let raw = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .map(|(_, t)| t)
        .ok_or_else(fail)?;
    let claims = app
        .settings
        .verifier
        .as_ref()
        .ok_or_else(fail)?
        .verify(raw)
        .await
        .map_err(|_| fail())?;
    let at = claims["auth_time"]
        .as_f64()
        .filter(|t| t.is_finite())
        .ok_or_else(fail)?;
    let now = now() as f64;
    if at > now + 60.0
        || now - at > app.settings.native.max_age as f64
        || !text(&claims, "sub").is_some_and(valid_subject)
    {
        return Err(fail());
    }
    let sid = claims
        .get("sid")
        .filter(|v| !v.is_null())
        .or_else(|| claims.get("session_state"));
    if sid.is_some_and(|v| !v.is_null() && !v.is_string()) {
        return Err(fail());
    }
    Ok((id(&user)?, json!({"subject":claims["sub"],"sid":sid})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    provider: String,
}
async fn begin_link(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<Link>,
) -> Result<Json<Value>, Error> {
    let o = &app.settings.native;
    o.active()?;
    let (_, who) = recent(&app, &h, peer).await?;
    provider(&v.provider)?;
    let id = issue();
    let nonce = issue();
    save(&app,&id,json!({"kind":"link-begin","provider":v.provider,"nonce":nonce,"keycloak_subject":who["subject"],"keycloak_session_id":who["sid"]}),o.links).await?;
    Ok(Json(
        json!({"transaction_id":id,"nonce":nonce,"expires_in":o.links}),
    ))
}
async fn finish_link(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    OriginalUri(uri): OriginalUri,
    h: HeaderMap,
    Json(c): Json<Credential>,
) -> Result<Json<Value>, Error> {
    app.settings.native.active()?;
    let (uid, who) = recent(&app, &h, peer).await?;
    let email = uri.path().contains("/email-link-confirmations/");
    if email && (c.id_token.is_some() || c.authorization_code.is_some()) {
        return Err(validation());
    }
    let r = take(
        &app,
        &c.transaction_id,
        if email {
            "email-link-confirmation"
        } else {
            "link-begin"
        },
    )
    .await?;
    if r["keycloak_subject"] != who["subject"]
        || (email && r["local_user_id"] != uid)
        || (!email && !r["keycloak_session_id"].is_null() && r["keycloak_session_id"] != who["sid"])
    {
        return Err(link_expired());
    }
    let k = provider(text(&r, "provider").ok_or_else(expired)?)?;
    let sub = if email {
        decoded(&r)?
    } else {
        let claims = proof(&app, &r, &c).await?;
        text(&claims, "sub").ok_or_else(invalid)?.to_string()
    };
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    sqlx::query("SELECT id FROM users WHERE id=$1 AND status='active' FOR UPDATE")
        .bind(uid)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| internal())?;
    let conflicts:Vec<(i32,String)>=sqlx::query_as("SELECT user_id,provider_user_id FROM user_identities WHERE provider=$1 AND (user_id=$2 OR provider_user_id=$3) FOR UPDATE")
        .bind(k).bind(uid).bind(&sub).fetch_all(&mut *tx).await.map_err(|_|internal())?;
    for (owner, other) in &conflicts {
        if *owner != uid {
            return Err(err(409, json!("provider_identity_already_linked")));
        }
        if other != &sub {
            return Err(err(409, json!("provider_already_linked")));
        }
    }
    let state = crate::identity::account_admin::keycloak::link_identity(
        &app,
        text(&who, "subject").ok_or_else(invalid)?,
        k,
        &sub,
    )
    .await?;
    if conflicts.is_empty() {
        sqlx::query("INSERT INTO user_identities(user_id,provider,provider_user_id,email_verified,raw_email_is_private,updated_at) VALUES($1,$2,$3,false,false,now())")
            .bind(uid).bind(k).bind(&sub).execute(&mut *tx).await.map_err(|_|err(409,json!("provider_identity_already_linked")))?;
    }
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(json!({"provider":k,"status":state})))
}
