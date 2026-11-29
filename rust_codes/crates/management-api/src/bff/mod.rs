pub mod browser;
mod links;
pub mod native;
pub mod proxy;
mod replay_body;
use crate::{
    App, Error, digest, err,
    identity::local::tokens,
    internal,
    registry::{canonical, now},
};
use axum::{
    Json, Router,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use redis::{AsyncCommands, aio::MultiplexedConnection};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use uuid::Uuid;

pub(crate) fn routes() -> Router<App> {
    native::routes()
        .route("/bff/auth/login", post(browser::password_login))
        .route("/bff/auth/logout", post(browser::end))
        .route("/bff/auth/oidc/login", get(browser::start))
        .route("/bff/auth/oidc/callback", get(browser::callback))
        .route("/bff/auth/oidc/logout", get(browser::end_redirect))
        .route(
            "/bff/{service}/",
            get(proxy::forward_root)
                .post(proxy::forward_root)
                .put(proxy::forward_root)
                .patch(proxy::forward_root)
                .delete(proxy::forward_root)
                .head(proxy::forward_root),
        )
        .route(
            "/bff/{service}/{*path}",
            get(proxy::forward)
                .post(proxy::forward)
                .put(proxy::forward)
                .patch(proxy::forward)
                .delete(proxy::forward)
                .head(proxy::forward),
        )
        .route("/bff/auth/account", get(account))
        .route("/bff/auth/session", get(session))
        .route("/bff/auth/csrf", get(csrf))
}

pub async fn account(State(app): State<App>) -> Result<Response, Error> {
    Ok(Redirect::temporary(
        app.settings
            .account
            .as_deref()
            .ok_or_else(|| err(404, json!("identity_provider_unavailable")))?,
    )
    .into_response())
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct User {
    id: i64,
    username: String,
    display_name: String,
    role: String,
    group_id: Option<i64>,
    status: String,
}
struct Session {
    key: String,
    id: String,
    raw: String,
    data: Value,
}
fn expired() -> Error {
    err(401, json!("app_session_expired"))
}
fn changed() -> Error {
    err(
        409,
        json!({"code":"deployment_configuration_changed","message":"Deployment configuration changed; sign in again."}),
    )
}
fn service() -> Error {
    err(503, json!("session_store_unavailable"))
}
fn refresh_busy() -> Error {
    err(503, json!("session_refresh_busy"))
}
fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut cookies = headers
        .get_all("cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .filter_map(|s| s.trim().split_once('='))
        .filter(|(k, _)| *k == name)
        .map(|(_, v)| v);
    let id = cookies.next()?;
    if cookies.next().is_some()
        || id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return None;
    }
    Some(id.into())
}
async fn read(conn: &mut MultiplexedConnection, id: String) -> Result<Session, Error> {
    let key = format!("bff:session:{}", digest(&id));
    let raw: String = conn
        .get::<_, Option<String>>(&key)
        .await
        .map_err(|_| service())?
        .ok_or_else(expired)?;
    let data: Value = serde_json::from_str(&raw).map_err(|_| internal())?;
    if data["revoked"] != false {
        return Err(expired());
    }
    Ok(Session { key, id, raw, data })
}
pub async fn binding(
    app: &App,
    headers: &HeaderMap,
    peer: SocketAddr,
) -> Result<(Value, String), Error> {
    let authority = headers
        .get("host")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<axum::http::uri::Authority>().ok())
        .ok_or_else(changed)?;
    let host = authority.host().trim_matches(['[', ']']);
    let local = app.settings.development.filter(|_| {
        peer.ip().is_loopback()
            && (host.eq_ignore_ascii_case("localhost")
                || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()))
    });
    // The server binds loopback only. The configured ingress terminates TLS and strips browser forwarding headers.
    let trusted_tls = peer.ip().is_loopback()
        && headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            == Some("https");
    if local.is_none() && !trusted_tls {
        return Err(err(
            409,
            json!({"code":"unknown_deployment_origin","message":"This API origin is not registered as a deployment."}),
        ));
    }
    let url = canonical(
        &format!("https://{authority}{}", app.settings.base_path),
        &app.settings.base_path,
    )
    .ok_or_else(changed)?;
    let row:Option<(Uuid,Uuid,i32,String,String,String)>=sqlx::query_as("SELECT d.id,d.tenant_id,d.config_revision,d.status,t.status,d.api_base_url FROM deployments d JOIN tenants t ON d.tenant_id=t.id WHERE (CASE WHEN $1::uuid IS NULL THEN d.api_base_url=$2 ELSE d.id=$1 END)")
        .bind(local).bind(url).fetch_optional(&app.db).await.map_err(|_|internal())?;
    let (id,tenant,revision,status,tenant_status,base)=row.ok_or_else(||err(409,json!({"code":"unknown_deployment_origin","message":"This API origin is not registered as a deployment."})))?;
    if tenant_status != "active" {
        return Err(err(
            409,
            json!({"code":"tenant_disabled","message":"This tenant is disabled; sign in is unavailable."}),
        ));
    }
    if status != "active" {
        return Err(err(
            409,
            json!({"code":"deployment_revoked","message":"This deployment is revoked; sign in is unavailable."}),
        ));
    }
    let binding = json!({"deployment_id":id,"tenant_id":tenant,"config_revision":revision});
    Ok((binding, base))
}
async fn current(
    app: &App,
    headers: &HeaderMap,
    peer: SocketAddr,
) -> Result<(MultiplexedConnection, Session, Value, String), Error> {
    let id = cookie(headers, &app.settings.cookie).ok_or_else(expired)?;
    let mut conn = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| service())?;
    let session = read(&mut conn, id).await?;
    if !session.data["deployment"].is_object() {
        return Err(changed());
    }
    let (binding, base) = binding(app, headers, peer).await?;
    if binding != session.data["deployment"] {
        return Err(changed());
    }
    Ok((conn, session, binding, base))
}
async fn roll(
    app: &App,
    conn: &mut MultiplexedConnection,
    s: &Session,
    body: Value,
) -> Result<Response, Error> {
    let live: bool = conn
        .expire(&s.key, app.settings.session_ttl as i64)
        .await
        .map_err(|_| service())?;
    if !live {
        return Err(expired());
    }
    let secure = if app.settings.cookie_secure {
        "; Secure"
    } else {
        ""
    };
    let cookie = format!(
        "{}={}; HttpOnly; Max-Age={}; Path=/; SameSite=lax{secure}",
        app.settings.cookie, s.id, app.settings.session_ttl
    );
    let mut res = Json(body).into_response();
    res.headers_mut().insert(
        "set-cookie",
        HeaderValue::from_str(&cookie).map_err(|_| internal())?,
    );
    Ok(res)
}
pub async fn csrf(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let (mut conn, s, _, _) = current(&app, &headers, peer).await?;
    let csrf = s.data["csrf_secret"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(internal)?;
    roll(&app, &mut conn, &s, json!({"csrf_token":csrf})).await
}
fn unverified_exp(token: &str) -> u64 {
    token
        .split('.')
        .nth(1)
        .and_then(|v| URL_SAFE_NO_PAD.decode(v).ok())
        .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
        .and_then(|v| v["exp"].as_u64())
        .unwrap_or(0)
}
async fn oidc_refresh(
    app: &App,
    conn: &mut MultiplexedConnection,
    s: &Session,
    refresh: &str,
    owner: &str,
    lock: &str,
) -> Result<Value, Error> {
    let settings = &app.settings;
    let verifier = settings.verifier.as_ref().ok_or_else(service)?;
    let cipher = settings.cipher.as_ref().ok_or_else(service)?;
    if settings.token_url.is_empty()
        || settings.oidc_client.is_empty()
        || settings.oidc_secret.is_empty()
    {
        return Err(service());
    }
    let response = app
        .http
        .post(&settings.token_url)
        .basic_auth(&settings.oidc_client, Some(&settings.oidc_secret))
        .form(&[("grant_type", "refresh_token"), ("refresh_token", refresh)])
        .send()
        .await
        .map_err(|_| service())?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let response = response.json::<Value>().await.unwrap_or(Value::Null);
        if status == 401 || (status == 400 && response["error"] == "invalid_grant") {
            redis::Script::new("if redis.call('GET',KEYS[2])==ARGV[2] and redis.call('GET',KEYS[1])==ARGV[1] then return redis.call('DEL',KEYS[1]) end return 0").key(&s.key).key(lock).arg(&s.raw).arg(owner).invoke_async::<i32>(conn).await.map_err(|_|service())?;
            return Err(expired());
        }
        return Err(service());
    }
    let pair: Value = response.json().await.map_err(|_| service())?;
    let access = pair["access_token"].as_str().ok_or_else(service)?;
    let refresh = pair["refresh_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(service)?;
    let claims = verifier.verify(access).await.map_err(|_| service())?;
    let mut data = s.data.clone();
    data["access_token_encrypted"] = json!(cipher.encrypt(access.as_bytes()));
    data["refresh_token_encrypted"] = json!(cipher.encrypt(refresh.as_bytes()));
    data["access_expires_at"] = claims["exp"].clone();
    data["refresh_expires_at"] = json!(unverified_exp(refresh));
    data["updated_at"] = json!(now());
    let saved:i32=redis::Script::new("if redis.call('GET',KEYS[1])==ARGV[1] and redis.call('GET',KEYS[2])==ARGV[2] then redis.call('SET',KEYS[1],ARGV[3],'EX',ARGV[4]); return 1 end return 0")
        .key(&s.key).key(lock).arg(&s.raw).arg(owner).arg(data.to_string()).arg(settings.session_ttl).invoke_async(conn).await.map_err(|_|service())?;
    if saved != 1 {
        return Err(refresh_busy());
    }
    Ok(data)
}
async fn live(
    app: &App,
    conn: &mut MultiplexedConnection,
    s: &mut Session,
    base: &str,
    force: bool,
) -> Result<(), Error> {
    let oidc = s.data["auth_provider"] == "oidc";
    if oidc && s.data["oidc_session_mode"] != "online_sso_v1" {
        return Err(expired());
    }
    let cipher = app.settings.cipher.as_ref().ok_or_else(service)?;
    let decode = |field: &str| {
        s.data[field]
            .as_str()
            .and_then(|v| cipher.decrypt(v).ok())
            .and_then(|v| String::from_utf8(v).ok())
            .filter(|s| !s.is_empty())
            .ok_or_else(service)
    };
    let _access = decode("access_token_encrypted")?;
    let refresh = decode("refresh_token_encrypted")?;
    if !force
        && s.data["access_expires_at"].as_u64().unwrap_or(0)
            > now().saturating_add(app.settings.refresh_before)
    {
        return Ok(());
    }
    let lock = format!("{}:refresh-lock", s.key);
    let owner = Uuid::new_v4().to_string();
    let acquired: Option<String> = redis::cmd("SET")
        .arg(&lock)
        .arg(&owner)
        .arg("NX")
        .arg("EX")
        .arg(30)
        .query_async(conn)
        .await
        .map_err(|_| service())?;
    if acquired.is_none() {
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let latest = read(conn, s.id.clone()).await?;
            if latest.data["access_token_encrypted"] != s.data["access_token_encrypted"]
                && latest.data["access_expires_at"].as_u64().unwrap_or(0) > now()
                && latest.data["deployment"] == s.data["deployment"]
            {
                *s = latest;
                return Ok(());
            }
        }
        return if s.data["access_expires_at"].as_u64().unwrap_or(0) > now() {
            Ok(())
        } else {
            Err(refresh_busy())
        };
    }
    let result=async{
        // Another owner may already have rotated the token between the initial read and lock acquisition.
        let latest=read(conn,s.id.clone()).await?;
        if latest.raw!=s.raw{return Err(refresh_busy())}
        if oidc{return oidc_refresh(app,conn,s,&refresh,&owner,&lock).await}
        let pair=tokens::rotate(app,&refresh,&s.data["deployment"],base).await?;
        let mut data=s.data.clone();
        for kind in ["access","refresh"]{
            let token=pair[format!("{kind}_token")].as_str().ok_or_else(service)?;
            data[format!("{kind}_token_encrypted")]=json!(cipher.encrypt(token.as_bytes()));
            data[format!("{kind}_expires_at")]=json!(unverified_exp(token));
        }
        data["feature_names"]=pair["feature_names"].clone();data["updated_at"]=json!(now());
        let saved:i32=redis::Script::new("if redis.call('GET',KEYS[1])==ARGV[1] and redis.call('GET',KEYS[2])==ARGV[2] then redis.call('SET',KEYS[1],ARGV[3],'EX',ARGV[4]); return 1 end return 0")
            .key(&s.key).key(&lock).arg(&s.raw).arg(&owner).arg(data.to_string()).arg(app.settings.session_ttl).invoke_async(conn).await.map_err(|_|service())?;
        if saved!=1{return Err(refresh_busy())} Ok(data)
    }.await;
    let _: i32 = redis::Script::new(
        "if redis.call('GET',KEYS[1])==ARGV[1] then return redis.call('DEL',KEYS[1]) end return 0",
    )
    .key(&lock)
    .arg(owner)
    .invoke_async(conn)
    .await
    .map_err(|_| service())?;
    s.data = result?;
    s.raw = s.data.to_string();
    Ok(())
}
pub(crate) async fn playback_credentials(
    app: &App,
    headers: &HeaderMap,
    peer: SocketAddr,
) -> Result<(String, String), Error> {
    let (mut conn, mut session, _, base) = current(app, headers, peer).await?;
    browser::check_csrf(app, headers, &session)?;
    live(app, &mut conn, &mut session, &base, false).await?;
    let token = access_token(app, &session)?;
    Ok((token, session.key))
}
fn access_token(app: &App, session: &Session) -> Result<String, Error> {
    let cipher = app.settings.cipher.as_ref().ok_or_else(service)?;
    session.data["access_token_encrypted"]
        .as_str()
        .and_then(|v| cipher.decrypt(v).ok())
        .and_then(|v| String::from_utf8(v).ok())
        .filter(|s| !s.is_empty())
        .ok_or_else(service)
}
pub async fn session(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let (mut conn, mut s, binding, base) = current(&app, &headers, peer).await?;
    live(&app, &mut conn, &mut s, &base, false).await?;
    let user: User = serde_json::from_value(s.data["user"].clone()).map_err(|_| internal())?;
    let features: Vec<String> =
        serde_json::from_value(s.data.get("feature_names").cloned().unwrap_or(json!([])))
            .map_err(|_| internal())?;
    roll(
        &app,
        &mut conn,
        &s,
        json!({"authenticated":true,"user":user,"feature_names":features,"deployment":binding}),
    )
    .await
}
