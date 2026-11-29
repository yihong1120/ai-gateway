use crate::{App, Error, digest, err, internal, registry::window};
use argon2::{Algorithm, Argon2, Params, PasswordHasher, Version, password_hash::SaltString};
use axum::{
    Json,
    extract::{ConnectInfo, State},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use std::{net::SocketAddr, time::Duration};
#[derive(Clone, Copy, PartialEq)]
enum Purpose {
    Reset,
    Verify,
}
impl Purpose {
    fn name(self) -> &'static str {
        match self {
            Self::Reset => "reset_password",
            Self::Verify => "verify_email",
        }
    }
    fn error(self, status: u16, data: Value) -> Error {
        if self == Self::Reset {
            Error(
                axum::http::StatusCode::from_u16(status).unwrap(),
                data,
                None,
            )
        } else {
            err(status, data)
        }
    }
    fn invalid(self, used: bool) -> Error {
        let (code, message) = match (self, used) {
            (Self::Reset, _) => ("reset_token_invalid", "Reset token is invalid or expired."),
            (Self::Verify, true) => ("token_used", "Token already used."),
            (Self::Verify, false) => ("invalid_or_expired_token", "Token is invalid or expired."),
        };
        self.error(400, json!({"code":code,"message":message}))
    }
    fn database(self) -> Error {
        self.error(503,json!({"code":"database_error","message":"Account update could not be confirmed; retry the link."}))
    }
}
#[derive(Deserialize)]
pub struct Verify {
    token: String,
}
#[derive(Deserialize)]
pub struct Reset {
    token: Option<String>,
    new_password: Option<String>,
}
#[derive(Deserialize)]
pub struct Email {
    email: String,
}
pub(crate) fn minimum(password: &str) -> Result<(), Error> {
    if password.chars().count() < 8 {
        return Err(err(
            400,
            json!({"code":"password_too_short","message":"Password is too short.","min_length":8}),
        ));
    }
    Ok(())
}
pub(crate) async fn hash_password(password: String) -> Result<String, Error> {
    tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        let params = Params::new(65536, 3, 4, None).map_err(|_| ())?;
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password(password.as_bytes(), &salt)
            .map(|x| x.to_string())
            .map_err(|_| ())
    })
    .await
    .map_err(|_| internal())?
    .map_err(|_| internal())
}
pub(crate) fn require_local(app: &App) -> Result<(), Error> {
    if app.settings.external {
        return Err(err(
            409,
            json!({"code":"password_managed_by_identity_provider","account_url":app.settings.account}),
        ));
    }
    Ok(())
}
async fn consume(
    app: &App,
    raw: &str,
    purpose: Purpose,
    password: Option<String>,
) -> Result<Value, Error> {
    let db = || purpose.database();
    let mut tx = app.db.begin().await.map_err(|_| db())?;
    let token = digest(raw.trim());
    let uid: i32 = sqlx::query_scalar(
        "SELECT user_id FROM account_action_tokens WHERE token_hash=$1 AND purpose=$2",
    )
    .bind(&token)
    .bind(purpose.name())
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| db())?
    .ok_or_else(|| purpose.invalid(false))?;
    // Lock in the issuer's order, then re-read the token after waiting for the locks.
    let status: String = sqlx::query_scalar("SELECT status FROM users WHERE id=$1 FOR UPDATE")
        .bind(uid)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| db())?
        .ok_or_else(|| purpose.invalid(false))?;
    let email: Option<String> =
        sqlx::query_scalar("SELECT email FROM user_profiles WHERE user_id=$1 FOR UPDATE")
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| db())?;
    let row:Option<(bool,bool,String)>=sqlx::query_as("SELECT consumed_at IS NOT NULL,delivery<>'rejected' AND expires_at>clock_timestamp(),email FROM account_action_tokens WHERE token_hash=$1 AND user_id=$2 AND purpose=$3 FOR UPDATE")
        .bind(&token).bind(uid).bind(purpose.name()).fetch_optional(&mut *tx).await.map_err(|_|db())?;
    let (used, active, stored) = row.ok_or_else(|| purpose.invalid(false))?;
    if used || !active || email.as_deref() != Some(&stored) {
        return Err(purpose.invalid(used));
    }
    let status = if let Some(password) = password {
        let hash = hash_password(password).await.map_err(|_| db())?;
        sqlx::query("UPDATE users SET password_hash=$2,updated_at=now() WHERE id=$1")
            .bind(uid)
            .bind(hash)
            .execute(&mut *tx)
            .await
            .map_err(|_| db())?;
        status
    } else {
        sqlx::query_scalar("UPDATE users SET email_verified_at=coalesce(email_verified_at,now()),status=CASE WHEN status='email_unverified' THEN 'pending_admin_approval' ELSE status END,updated_at=now() WHERE id=$1 RETURNING status").bind(uid).fetch_one(&mut *tx).await.map_err(|_|db())?
    };
    sqlx::query("UPDATE account_action_tokens SET consumed_at=clock_timestamp(),revocation_pending=$2 WHERE token_hash=$1")
        .bind(&token).bind(purpose==Purpose::Reset).execute(&mut *tx).await.map_err(|_|db())?;
    tx.commit().await.map_err(|_| db())?;
    if purpose == Purpose::Reset {
        let _ = tokio::time::timeout(Duration::from_secs(10), drain(app, Some(&token))).await;
        return Ok(json!({"message":"Password reset successfully."}));
    }
    if !matches!(status.as_str(), "active" | "pending_admin_approval") {
        return Err(err(
            403,
            json!({"code":"account_not_verifiable","status":status}),
        ));
    }
    Ok(json!({"message":"Email verified successfully.","code":"email_verified","status":status}))
}
pub async fn verify(
    State(app): State<App>,
    Json(input): Json<Verify>,
) -> Result<Json<Value>, Error> {
    Ok(Json(
        consume(&app, &input.token, Purpose::Verify, None).await?,
    ))
}
pub async fn reset(State(app): State<App>, Json(input): Json<Reset>) -> Result<Json<Value>, Error> {
    require_local(&app)?;
    let password = input.new_password.unwrap_or_default();
    if password.chars().count() < 8 {
        return Err(Purpose::Reset.error(
            400,
            json!({"code":"password_too_short","message":"Password is too short.","min_length":8}),
        ));
    }
    Ok(Json(
        consume(
            &app,
            &input.token.unwrap_or_default(),
            Purpose::Reset,
            Some(password),
        )
        .await?,
    ))
}

const REVOKE: &str = r#"
if redis.call('EXISTS',KEYS[5])==0 then
  redis.call('INCR',KEYS[1]); redis.call('INCR',KEYS[2]); redis.call('DEL',KEYS[3],KEYS[4])
  redis.call('SET',KEYS[5],'1','EX',2592000)
end
for _,id in ipairs(ARGV) do
  local index='login_pairs:account:'..id
  for _,pair in ipairs(redis.call('SMEMBERS',index)) do
    redis.call('DEL','login_fail:pair:'..pair,'login_cooldown:pair:'..pair)
  end
  redis.call('DEL',index,'login_fail:account:'..id,'login_lock:account:'..id)
end
return 1
"#;
pub(crate) async fn drain(app: &App, action: Option<&str>) -> Result<(), ()> {
    let mut tx = app.db.begin().await.map_err(|_| ())?;
    let rows:Vec<(String,String,String)>=sqlx::query_as("SELECT a.token_hash,u.username,a.email FROM account_action_tokens a JOIN users u ON u.id=a.user_id WHERE a.revocation_pending AND ($1::text IS NULL OR a.token_hash=$1) ORDER BY a.created_at LIMIT 32 FOR UPDATE OF a SKIP LOCKED")
        .bind(action).fetch_all(&mut *tx).await.map_err(|_|())?;
    if rows.is_empty() {
        return Ok(());
    }
    let mut conn = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| ())?;
    for (hash, name, email) in rows {
        let prefix = format!("construction-hazard-detection:sessions:{}", digest(&name));
        redis::Script::new(REVOKE)
            .key(format!("{prefix}:session-epoch"))
            .key(format!("{prefix}:access-epoch"))
            .key(format!("{prefix}:access"))
            .key(format!("construction-hazard-detection:user_cache:{name}"))
            .key(format!("auth:account-revoked:{hash}"))
            .arg(digest(&name.trim().to_lowercase()))
            .arg(digest(&email.trim().to_lowercase()))
            .invoke_async::<i32>(&mut conn)
            .await
            .map_err(|_| ())?;
        sqlx::query(
            "UPDATE account_action_tokens SET revocation_pending=false WHERE token_hash=$1",
        )
        .bind(hash)
        .execute(&mut *tx)
        .await
        .map_err(|_| ())?;
    }
    tx.commit().await.map_err(|_| ())
}
pub async fn worker(app: App) {
    loop {
        let _ = tokio::time::timeout(Duration::from_secs(15), drain(&app, None)).await;
        tokio::time::sleep(Duration::from_secs(30)).await
    }
}

pub(crate) fn address(raw: &str) -> Result<String, Error> {
    let email = raw.trim().to_lowercase();
    if !email_address::EmailAddress::is_valid(&email) {
        return Err(err(
            422,
            json!([{"loc":["body","email"],"msg":"value is not a valid email address","type":"value_error"}]),
        ));
    }
    Ok(email)
}
async fn limit(
    app: &App,
    key: String,
    ttl: u64,
    max: u64,
    code: Option<&str>,
) -> Result<(), Error> {
    let mut con = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| internal())?;
    let (used, left) = window(&mut con, key, ttl).await.map_err(|_| internal())?;
    if used <= max {
        return Ok(());
    }
    if let Some(code) = code {
        let mut limit = err(429, json!({"code":code,"retry_after_seconds":left}));
        limit.2 = Some(left);
        return Err(limit);
    }
    Err(err(429, json!("Too many requests.")))
}

pub async fn forgot(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(input): Json<Email>,
) -> Result<Json<Value>, Error> {
    let email = address(&input.email)?;
    require_local(&app)?;
    limit(
        &app,
        format!("password_reset_rate:email:{}", digest(&email)),
        app.settings.reset_rate,
        1,
        None,
    )
    .await?;
    limit(
        &app,
        format!(
            "password_reset_rate:ip:{}",
            digest(
                &crate::client_ip(&headers, peer)
                    .unwrap_or(peer.ip())
                    .to_string()
            )
        ),
        app.settings.ip_window,
        app.settings.ip_limit,
        None,
    )
    .await?;
    Ok(Json(deliver(&app, email, Purpose::Reset).await?))
}
pub async fn resend(
    State(app): State<App>,
    Json(input): Json<Email>,
) -> Result<Json<Value>, Error> {
    let email = address(&input.email)?;
    limit(
        &app,
        format!("email_verification_rate:email:{}", digest(&email)),
        app.settings.resend_rate,
        1,
        Some("verification_resend_rate_limited"),
    )
    .await?;
    limit(
        &app,
        format!("email_verification_daily_rate:email:{}", digest(&email)),
        app.settings.daily_window,
        app.settings.daily_limit,
        Some("verification_daily_limit_exceeded"),
    )
    .await?;
    Ok(Json(deliver(&app, email, Purpose::Verify).await?))
}

async fn prepare(
    tx: &mut Transaction<'_, Postgres>,
    uid: i32,
    email: &str,
    purpose: Purpose,
    ttl: u64,
) -> Result<String, Error> {
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(uid)
        .fetch_one(&mut **tx)
        .await
        .map_err(|_| internal())?;
    let current: Option<String> =
        sqlx::query_scalar("SELECT email FROM user_profiles WHERE user_id=$1 FOR UPDATE")
            .bind(uid)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|_| internal())?;
    if current.as_deref() != Some(email) {
        return Err(err(
            409,
            json!("Account email changed; request a new link."),
        ));
    }
    let mut bytes = [0u8; 48];
    OsRng.fill_bytes(&mut bytes);
    let raw = URL_SAFE_NO_PAD.encode(bytes);
    sqlx::query("UPDATE account_action_tokens SET consumed_at=now() WHERE user_id=$1 AND purpose=$2 AND consumed_at IS NULL").bind(uid).bind(purpose.name()).execute(&mut **tx).await.map_err(|_|internal())?;
    sqlx::query("INSERT INTO account_action_tokens(token_hash,user_id,purpose,email,expires_at,delivery,revocation_pending) VALUES($1,$2,$3,$4,now()+$5*interval '1 second','prepared',false)")
        .bind(digest(&raw)).bind(uid).bind(purpose.name()).bind(email).bind(ttl as f64).execute(&mut **tx).await.map_err(|_|internal())?;
    Ok(raw)
}
pub(crate) async fn signup_email(app: &App, email: String) -> Result<(), Error> {
    deliver(app, email, Purpose::Verify).await.map(|_| ())
}
async fn deliver(app: &App, email: String, purpose: Purpose) -> Result<Value, Error> {
    let reset = purpose == Purpose::Reset;
    let sent = if reset {
        json!({"message":"If the email exists, a reset link has been sent."})
    } else {
        json!({"message":"If the account requires verification, a verification email has been sent.","code":"verification_email_sent"})
    };
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let row:Option<(i32,String,String,bool)>=sqlx::query_as("SELECT u.id,u.username,u.status,u.email_verified_at IS NOT NULL FROM users u JOIN user_profiles p ON p.user_id=u.id WHERE p.email=$1 FOR UPDATE OF u")
        .bind(&email).fetch_optional(&mut *tx).await.map_err(|_|internal())?;
    let Some((uid, username, status, verified)) = row else {
        return Ok(sent);
    };
    if !reset && (verified || status != "email_unverified") {
        return Ok(sent);
    }
    let s = &app.settings;
    if s.mail_key.is_empty() || s.sender.is_empty() {
        return Err(internal());
    }
    let ttl = if reset { s.reset_ttl } else { s.verify_ttl };
    let raw = prepare(&mut tx, uid, &email, purpose, ttl).await?;
    tx.commit().await.map_err(|_| internal())?;
    let path = if reset {
        "reset_password"
    } else {
        "verify-email"
    };
    let link = format!("{}/{path}?token={raw}", s.public_url);
    let mut payload =
        json!({"sender":{"email":s.sender,"name":s.sender_name},"to":[{"email":email}]});
    if !reset {
        payload["params"] = json!({"username":username,"verify_url":link,"VERIFY_URL":link,"expires_hours":(ttl/3600).max(1)});
    }
    if reset {
        payload["subject"] = json!("Reset your password");
        payload["htmlContent"] = json!(format!(
            r#"<p>Use the link below to reset your password.</p><p><a href="{link}">Reset password</a></p><p>This link expires soon. If you did not request this, you can ignore this email.</p>"#
        ));
        payload["textContent"] = json!(format!(
            "Use the following link to reset your password:\n{link}\n\nThis link expires soon. If you did not request this, you can ignore this email."
        ));
    } else if s.template > 0 {
        payload["templateId"] = json!(s.template)
    } else {
        let hours = (ttl / 3600).max(1);
        payload["subject"] = json!("Verify your Visionnaire account");
        payload["textContent"] = json!(format!(
            "請使用以下連結完成信箱驗證：\n{link}\n\n此連結將於 {hours} 小時後失效。"
        ));
        payload["htmlContent"] = json!(format!(
            r#"<p>請點擊下方連結完成信箱驗證。</p><p><a href="{link}">驗證信箱</a></p><p>此連結將於 {hours} 小時後失效。</p>"#
        ));
    }
    let app = app.clone();
    // If the HTTP caller disconnects after issue, finish recording the provider outcome.
    let state=tokio::spawn(async move{
        let res=app.http.post(&app.settings.mail_url).header("accept","application/json").header("api-key",&app.settings.mail_key).json(&payload).send().await;
        let state=match res.map(|r|r.status()){Ok(code) if code.is_success()=>"sent",Ok(code) if code.is_client_error()&&code.as_u16()!=408=>"rejected",_=>"unknown"};
        let _=sqlx::query("UPDATE account_action_tokens SET delivery=$2,consumed_at=CASE WHEN $2='rejected' THEN now() ELSE consumed_at END WHERE token_hash=$1").bind(digest(&raw)).bind(state).execute(&app.db).await;
        state
    }).await.map_err(|_|internal())?;
    if state == "rejected" {
        return Err(err(
            502,
            json!("Account email was rejected by the provider."),
        ));
    }
    let mut response = sent;
    if !reset {
        response["status"] = json!(status);
        if state != "sent" {
            response["code"] = json!("verification_email_pending");
        }
    }
    Ok(response)
}
