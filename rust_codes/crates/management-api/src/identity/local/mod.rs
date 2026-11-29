//! Local credentials and OIDC remain separate authorities; both bind to an active deployment.
mod guard;
pub(crate) mod tokens;
use crate::{
    App, Error,
    bff::binding,
    err, internal,
    settings::{flag, number, opt},
};
use argon2::{Argon2, PasswordHash, PasswordVerifier};
use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue},
    response::{IntoResponse, Response},
};
use redis::AsyncCommands;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::net::SocketAddr;
use subtle::ConstantTimeEq;
use uuid::Uuid;
pub struct Options {
    pub key: String,
    captcha: bool,
    secret: String,
    site: String,
    bypass: String,
    window: u64,
    cooldown_count: u64,
    cooldown: u64,
    lock_count: u64,
    lock: u64,
    pub(crate) legacy_browser: bool,
    cookie: String,
    path: String,
    domain: String,
    secure: bool,
    same: String,
    age: u64,
}
impl Options {
    pub fn load() -> Result<Self, ()> {
        let cookie = opt("WEB_REFRESH_COOKIE_NAME", "refresh_session");
        let path = opt("WEB_REFRESH_COOKIE_PATH", "/hazard/api/db_management");
        let domain = opt("WEB_REFRESH_COOKIE_DOMAIN", "");
        let same = opt("WEB_REFRESH_COOKIE_SAMESITE", "lax").to_lowercase();
        if cookie.is_empty()
            || !cookie
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            || !path.starts_with('/')
            || path.contains([';', '\r', '\n'])
            || domain.contains([';', '\r', '\n'])
            || !matches!(same.as_str(), "strict" | "lax" | "none")
        {
            return Err(());
        }
        Ok(Self {
            key: opt("AUTHJWT_SECRET_KEY", &opt("JWT_SECRET_KEY", "")),
            captcha: flag("HCAPTCHA_ENABLED", true)?,
            secret: opt("HCAPTCHA_SECRET_KEY", ""),
            site: opt("HCAPTCHA_SITE_KEY", ""),
            bypass: opt("HCAPTCHA_BYPASS_KEY", ""),
            window: number("LOGIN_FAILURE_WINDOW_SECONDS", 1800, 1, i32::MAX as u64)?,
            cooldown_count: number("LOGIN_COOLDOWN_THRESHOLD", 5, 1, i32::MAX as u64)?,
            cooldown: number("LOGIN_COOLDOWN_SECONDS", 300, 1, i32::MAX as u64)?,
            lock_count: number("LOGIN_LOCK_THRESHOLD", 10, 1, i32::MAX as u64)?,
            lock: number("LOGIN_LOCK_SECONDS", 1800, 1, i32::MAX as u64)?,
            legacy_browser: flag("LEGACY_WEB_TOKEN_ENDPOINTS_ENABLED", false)?,
            cookie,
            path,
            domain,
            same,
            age: number(
                "WEB_REFRESH_COOKIE_MAX_AGE_SECONDS",
                2592000,
                1,
                i64::MAX as u64,
            )?,
            secure: flag("WEB_REFRESH_COOKIE_SECURE", true)?,
        })
    }
}
#[derive(Deserialize)]
pub struct Login {
    identifier: String,
    password: String,
    hcaptcha_token: Option<String>,
}
#[derive(Deserialize, Default)]
pub struct Refresh {
    refresh_token: Option<String>,
}
fn header<'a>(h: &'a HeaderMap, key: &str) -> &'a str {
    h.get(key).and_then(|v| v.to_str().ok()).unwrap_or_default()
}
pub(crate) fn browser(h: &HeaderMap) -> bool {
    matches!(
        header(h, "x-client-platform")
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "web" | "flutter-web" | "browser"
    ) || matches!(
        header(h, "x-auth-mode")
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "cookie" | "web-cookie" | "web_cookie"
    ) || !header(h, "origin").is_empty()
        || !header(h, "sec-fetch-site").is_empty()
}
pub(crate) fn enabled(app: &App) -> Result<(), Error> {
    if app.settings.external {
        return Err(err(
            409,
            json!({"code":"login_managed_by_identity_provider","login_url":"/bff/auth/oidc/login"}),
        ));
    }
    if app.settings.local.key.is_empty() {
        return Err(internal());
    }
    Ok(())
}
pub(crate) fn response(app: &App, mut result: Value, web: bool) -> Result<Response, Error> {
    if !web {
        return Ok(Json(result).into_response());
    }
    let token = result
        .as_object_mut()
        .and_then(|m| m.remove("refresh_token"))
        .ok_or_else(internal)?;
    let mut r = Json(result).into_response();
    r.headers_mut().insert(
        "set-cookie",
        cookie_header(
            &app.settings.local,
            token.as_str().ok_or_else(internal)?,
            app.settings.local.age,
        )?,
    );
    Ok(r)
}
fn cookie_header(opts: &Options, value: &str, age: u64) -> Result<HeaderValue, Error> {
    let mut cookie = format!(
        "{}={}; Path={}; HttpOnly; SameSite={}; Max-Age={age}",
        opts.cookie, value, opts.path, opts.same
    );
    if opts.secure {
        cookie.push_str("; Secure")
    }
    if !opts.domain.is_empty() {
        cookie.push_str("; Domain=");
        cookie.push_str(&opts.domain)
    }
    HeaderValue::from_str(&cookie).map_err(|_| internal())
}
fn cookie_token<'a>(h: &'a HeaderMap, opts: &Options) -> Option<&'a str> {
    header(h, "cookie")
        .split(';')
        .filter_map(|v| v.trim().split_once('='))
        .find(|(k, _)| k == &opts.cookie)
        .map(|(_, v)| v)
}
async fn captcha(app: &App, h: &HeaderMap, token: Option<&str>) -> Result<(), Error> {
    let cfg = &app.settings.local;
    if !cfg.captcha
        || (!cfg.bypass.is_empty()
            && bool::from(
                header(h, "x-hcaptcha-bypass-key")
                    .as_bytes()
                    .ct_eq(cfg.bypass.as_bytes()),
            ))
    {
        return Ok(());
    }
    let value = token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err(400, json!("hCaptcha token required")))?;
    if cfg.secret.is_empty() || cfg.site.is_empty() {
        return Err(internal());
    }
    let fail = || err(403, json!("hCaptcha verification failed"));
    let reply = app
        .http
        .post("https://api.hcaptcha.com/siteverify")
        .form(&[
            ("secret", cfg.secret.as_str()),
            ("response", value),
            ("sitekey", cfg.site.as_str()),
        ])
        .send()
        .await
        .map_err(|_| fail())?;
    if !reply.status().is_success()
        || reply.json::<Value>().await.map_err(|_| fail())?["success"] != true
    {
        return Err(fail());
    }
    Ok(())
}
pub async fn authenticate(
    app: &App,
    h: &HeaderMap,
    peer: SocketAddr,
    login: Login,
) -> Result<Value, Error> {
    enabled(app)?;
    let (bind, base) = binding(app, h, peer).await?;
    captcha(app, h, login.hcaptcha_token.as_deref()).await?;
    let who = login.identifier.trim();
    let mut conn = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| internal())?;
    let guard = guard::Guard::new(
        who,
        &crate::client_ip(h, peer).unwrap_or(peer.ip()).to_string(),
    );
    guard.check(&mut conn, &app.settings.local).await?;
    let row=sqlx::query("SELECT u.id,u.username,u.password_hash,u.role,u.group_id,u.status,u.tenant_id FROM users u LEFT JOIN user_profiles p ON p.user_id=u.id WHERE u.username=$1 OR p.email=$2 ORDER BY (u.username=$1) DESC LIMIT 1")
        .bind(who).bind(who.to_lowercase()).fetch_optional(&app.db).await.map_err(|_|internal())?;
    if let Some(row) = row {
        let username: String = row.try_get("username").map_err(|_| internal())?;

        let id: i32 = row.try_get("id").map_err(|_| internal())?;
        let tenant: Option<Uuid> = row.try_get("tenant_id").map_err(|_| internal())?;
        let epochs = tokens::epochs(&mut conn, &username).await?;
        let hash: String = row.try_get("password_hash").map_err(|_| internal())?;
        let password = login.password;
        let matches = tokio::task::spawn_blocking(move || {
            PasswordHash::new(&hash).is_ok_and(|hash| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &hash)
                    .is_ok()
            })
        })
        .await
        .map_err(|_| internal())?;
        if matches {
            let current: Option<String> = sqlx::query_scalar(
                "SELECT password_hash FROM users WHERE username=$1 AND password_hash=$2",
            )
            .bind(&username)
            .bind(
                row.try_get::<String, _>("password_hash")
                    .map_err(|_| internal())?,
            )
            .fetch_optional(&app.db)
            .await
            .map_err(|_| internal())?;
            if current.is_none() {
                return Err(err(401, json!("Session changed")));
            }
            let status: String = row.try_get("status").map_err(|_| internal())?;
            let reason = match status.as_str() {
                "active" => None,
                "email_unverified" => Some((
                    "email_unverified",
                    "Please verify your email before logging in.",
                )),
                "pending_admin_approval" => Some((
                    "pending_admin_approval",
                    "Account is waiting for administrator approval.",
                )),
                "rejected" => Some(("account_rejected", "Account application was rejected.")),
                "suspended" => Some(("account_suspended", "Account is suspended.")),
                _ => Some(("account_inactive", "Account is not active.")),
            };
            if let Some((code, message)) = reason {
                return Err(err(
                    403,
                    json!({"code":code,"status":status,"message":message}),
                ));
            }
            guard.clear(&mut conn).await?;
            if json!(tenant) != bind["tenant_id"] {
                return Err(err(
                    403,
                    json!({"code":"tenant_access_denied","message":"This account does not belong to this deployment."}),
                ));
            }
            let group: Option<i32> = row.try_get("group_id").map_err(|_| internal())?;
            let features:Vec<String>=sqlx::query_scalar("SELECT f.feature_name FROM features f JOIN group_features gf ON gf.feature_id=f.id WHERE gf.group_id=$1").bind(group).fetch_all(&app.db).await.map_err(|_|internal())?;
            let role: String = row.try_get("role").map_err(|_| internal())?;
            let snapshot = json!({"db_user":{"username":username,"id":id,"status":status,"tenant_id":tenant,"group_id":group,"role":role},"feature_names":features});
            let mut pair =
                tokens::issue(app, &mut conn, &bind, &base, &snapshot, epochs, None, None).await?;
            pair["username"] = json!(username);
            pair["user_id"] = json!(id);
            pair["role"] = json!(role);
            if group.is_some() {
                pair["group_id"] = json!(group)
            }
            return Ok(pair);
        }
    }
    Err(guard.failure(&mut conn, &app.settings.local).await)
}
pub async fn login(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Login>,
) -> Result<Response, Error> {
    let web = browser(&headers);
    if web && !app.settings.local.legacy_browser {
        return Err(err(410, json!("use_bff_auth_endpoint")));
    }
    response(&app, authenticate(&app, &headers, peer, body).await?, web)
}
pub async fn refresh(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Option<Json<Refresh>>,
) -> Result<Response, Error> {
    let web = browser(&headers) || cookie_token(&headers, &app.settings.local).is_some();
    if browser(&headers) && !app.settings.local.legacy_browser {
        return Err(err(410, json!("use_bff_auth_endpoint")));
    }
    enabled(&app)?;
    let payload = body.map(|b| b.0).unwrap_or_default();
    let token = cookie_token(&headers, &app.settings.local)
        .filter(|s| !s.is_empty())
        .or(payload.refresh_token.as_deref().filter(|s| !s.is_empty()))
        .ok_or_else(|| err(401, json!("Missing refresh token")))?;
    let (bind, base) = binding(&app, &headers, peer).await?;
    let pair = tokens::rotate(&app, token, &bind, &base).await?;
    response(&app, pair, web)
}
pub async fn logout(
    State(app): State<App>,
    h: HeaderMap,
    body: Option<Json<Refresh>>,
) -> Result<Response, Error> {
    let payload = body.map(|b| b.0).unwrap_or_default();
    let token = payload
        .refresh_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| cookie_token(&h, &app.settings.local));
    tokens::logout(&app, header(&h, "authorization"), token).await?;
    let mut r = Json(json!({"message":"Logged out successfully."})).into_response();
    r.headers_mut()
        .insert("set-cookie", cookie_header(&app.settings.local, "", 0)?);
    Ok(r)
}
pub async fn actor(app: &App, h: &HeaderMap, peer: SocketAddr) -> Result<Value, Error> {
    let invalid = || err(401, json!("Invalid access token"));
    let raw = header(h, "authorization")
        .split_once(' ')
        .filter(|(s, t)| s.eq_ignore_ascii_case("bearer") && !t.is_empty())
        .map(|(_, v)| v)
        .ok_or_else(invalid)?;
    let (bind, base) = binding(app, h, peer).await?;
    let tenant = Uuid::parse_str(bind["tenant_id"].as_str().ok_or_else(internal)?)
        .map_err(|_| internal())?;
    let oidc = app
        .settings
        .verifier
        .as_ref()
        .filter(|v| v.matches_issuer(raw));
    let row=if let Some(verifier)=oidc{
        let claims=verifier.verify(raw).await.map_err(|e|if e==gateway_oidc::Error::Unavailable{err(503,json!("identity_provider_unavailable"))}else{invalid()})?;
        sqlx::query_as::<_,(i32,String,String,Option<i32>,Uuid)>("SELECT u.id,u.username,u.role,u.group_id,u.tenant_id FROM users u JOIN user_identities i ON i.user_id=u.id WHERE i.provider=$1 AND i.provider_user_id=$2 AND u.status='active' AND u.tenant_id=$3")
            .bind(opt("OIDC_IDENTITY_PROVIDER","keycloak")).bind(claims["sub"].as_str().ok_or_else(invalid)?).bind(tenant).fetch_optional(&app.db).await
    }else{
        if app.settings.external{return Err(invalid())}
        let claims=tokens::verify(app,raw,"access",Some((&bind,&base)),true)?;
        let jti=claims["jti"].as_str().ok_or_else(invalid)?;
        let mut con=app.redis.get_multiplexed_async_connection().await.map_err(|_|internal())?;
        if con.exists::<_,bool>(format!("auth:access-revoked:{}",crate::digest(jti))).await.map_err(|_|internal())? || redis::Script::new(include_str!("revoked.lua")).key(format!("auth:local:access:{}",crate::digest(jti))).invoke_async::<bool>(&mut con).await.map_err(|_|internal())?{return Err(invalid())}
        sqlx::query_as::<_,(i32,String,String,Option<i32>,Uuid)>("SELECT id,username,role,group_id,tenant_id FROM users WHERE id=$1 AND username=$2 AND status='active' AND tenant_id=$3")
            .bind(claims["subject"]["user_id"].as_i64().and_then(|n|i32::try_from(n).ok()).ok_or_else(invalid)?).bind(claims["sub"].as_str().ok_or_else(invalid)?).bind(tenant).fetch_optional(&app.db).await
    }.map_err(|_|internal())?.ok_or_else(invalid)?;
    Ok(
        json!({"id":row.0,"username":row.1,"role":row.2,"group_id":row.3,"tenant_id":row.4,"deployment_id":bind["deployment_id"],"config_revision":bind["config_revision"]}),
    )
}
