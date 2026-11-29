//! Verified Google/Apple identities for the local account authority.
pub(crate) mod legacy;
pub mod providers;
pub(crate) mod transactions;
use crate::{
    App, Error, bff, err,
    identity::{
        accounts::{Consent, store_consent, validate_consent},
        local,
    },
    internal,
    settings::opt,
};
use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use std::net::SocketAddr;
use uuid::Uuid;

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/auth/identities", get(identities))
        .route("/auth/identities/{identity_id}", delete(unlink))
        .route("/auth/google", post(google))
        .route("/auth/apple", post(apple))
        .route("/auth/apple/callback", get(callback).post(callback))
        .route("/auth/identities/{provider}/link", post(link))
}
#[derive(Default, Deserialize)]
pub(crate) struct SocialInput {
    id_token: Option<String>,
    identity_token: Option<String>,
    authorization_code: Option<String>,
    nonce: Option<String>,
    display_name: Option<String>,
    given_name: Option<String>,
    family_name: Option<String>,
    device_lang: Option<String>,
    #[serde(flatten)]
    consent: Consent,
}
fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v[k].as_str().map(str::trim).filter(|s| !s.is_empty())
}
fn local_mode(app: &App) -> Result<(), Error> {
    if app.settings.external {
        return Err(err(
            409,
            json!({"code":"social_identities_managed_by_identity_provider","account_url":app.settings.account}),
        ));
    }
    Ok(())
}
fn id(a: &Value) -> Result<i32, Error> {
    a["id"]
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(internal)
}
fn status(s: &str) -> Error {
    let code = match s {
        "email_unverified" | "pending_admin_approval" => s,
        "rejected" => "account_rejected",
        "suspended" => "account_suspended",
        _ => "user_not_active",
    };
    err(403, json!({"code":code,"status":s}))
}
fn foreign() -> Error {
    err(
        409,
        json!({"code":"identity_already_linked_to_another_user","message":"This provider account is already linked to another user."}),
    )
}
const IDENTITY: &str = "jsonb_build_object('id',id,'provider',provider,'email',email,'display_name',display_name,'linked_at',replace(to_jsonb(linked_at)#>>'{}','+00:00','Z'))";
async fn identities(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    let u = local::actor(&app, &h, peer).await?;
    local_mode(&app)?;
    let data:Value=sqlx::query_scalar(&format!("SELECT jsonb_build_object('has_password',left(password_hash,15)<>'oauth_disabled:', 'identities',coalesce((SELECT jsonb_agg({IDENTITY} ORDER BY linked_at,id) FROM user_identities WHERE user_id=u.id),'[]')) FROM users u WHERE u.id=$1"))
        .bind(id(&u)?).fetch_one(&app.db).await.map_err(|_|internal())?;
    Ok(Json(data))
}
async fn unlink(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(identity): Path<i32>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    let u = local::actor(&app, &h, peer).await?;
    local_mode(&app)?;
    let uid = id(&u)?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let password: String =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE id=$1 FOR UPDATE")
            .bind(uid)
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| internal())?;
    let ids: Vec<i32> =
        sqlx::query_scalar("SELECT id FROM user_identities WHERE user_id=$1 FOR UPDATE")
            .bind(uid)
            .fetch_all(&mut *tx)
            .await
            .map_err(|_| internal())?;
    if !ids.contains(&identity) {
        return Err(err(404, json!("Identity not found")));
    }
    if password.starts_with("oauth_disabled:") && ids.len() <= 1 {
        return Err(err(
            400,
            json!({"code":"last_login_method","message":"Cannot unlink the last login method."}),
        ));
    }
    sqlx::query("DELETE FROM user_identities WHERE user_id=$1 AND id=$2")
        .bind(uid)
        .bind(identity)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(json!({"message":"Identity unlinked successfully."})))
}
async fn store_identity(
    tx: &mut Transaction<'_, Postgres>,
    uid: i32,
    kind: &str,
    claims: &Value,
) -> Result<Value, Error> {
    let sub = text(claims, "sub").ok_or_else(internal)?;
    let existing:Option<(i32,String)>=sqlx::query_as("SELECT user_id,provider_user_id FROM user_identities WHERE provider=$1 AND (user_id=$2 OR provider_user_id=$3) ORDER BY (provider_user_id=$3) DESC LIMIT 1 FOR UPDATE")
        .bind(kind).bind(uid).bind(sub).fetch_optional(&mut **tx).await.map_err(|_|internal())?;
    if let Some((owner, linked)) = existing {
        if owner != uid {
            return Err(foreign());
        }
        if linked != sub {
            return Err(err(
                409,
                json!({"code":"provider_already_linked","message":format!("This user already has a different account linked for {kind}.")}),
            ));
        }
    }
    let email = text(claims, "email").map(str::to_lowercase);
    let full = text(claims, "name").map(str::to_owned).unwrap_or_else(|| {
        [text(claims, "given_name"), text(claims, "family_name")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ")
    });
    let private = claims["is_private_email"] == true
        || email
            .as_deref()
            .is_some_and(|s| s.ends_with("@privaterelay.appleid.com"));
    let query = format!(
        "INSERT INTO user_identities(user_id,provider,provider_user_id,email,email_verified,display_name,raw_profile,raw_email_is_private,updated_at) VALUES($1,$2,$3,$4,$5,nullif($6,''),$7,$8,now()) ON CONFLICT(provider,provider_user_id) DO UPDATE SET email=coalesce(excluded.email,user_identities.email),email_verified=excluded.email_verified,display_name=coalesce(excluded.display_name,user_identities.display_name),raw_profile=excluded.raw_profile,raw_email_is_private=excluded.raw_email_is_private,updated_at=now() WHERE excluded.user_id=user_identities.user_id RETURNING {IDENTITY}"
    );
    sqlx::query_scalar(&query)
        .bind(uid)
        .bind(kind)
        .bind(sub)
        .bind(email)
        .bind(claims["email_verified"] == true)
        .bind(full)
        .bind(claims)
        .bind(private)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|_| internal())?
        .ok_or_else(foreign)
}
async fn link(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(kind): Path<String>,
    h: HeaderMap,
    Json(body): Json<SocialInput>,
) -> Result<Json<Value>, Error> {
    let u = local::actor(&app, &h, peer).await?;
    local_mode(&app)?;
    let claims = app.settings.social.verify(&app, &kind, &body).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let uid = id(&u)?;
    sqlx::query("SELECT id FROM users WHERE id=$1 AND status='active' FOR UPDATE")
        .bind(uid)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| internal())?;
    let result = store_identity(&mut tx, uid, &kind, &claims).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(result))
}
async fn google(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(input): Json<SocialInput>,
) -> Result<Response, Error> {
    login(&app, peer, h, input, "google").await
}
async fn apple(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(input): Json<SocialInput>,
) -> Result<Response, Error> {
    login(&app, peer, h, input, "apple").await
}
fn username(kind: &str, sub: &str, email: &str) -> String {
    use blake2::{
        Blake2sVar,
        digest::{Update, VariableOutput},
    };
    let source = email.split('@').next().unwrap_or("");
    let mut base = String::new();
    let mut invalid = false;
    for c in source.chars() {
        if c.is_ascii_alphanumeric() || "_.-".contains(c) {
            base.push(c);
            invalid = false;
        } else if !invalid {
            base.push('_');
            invalid = true;
        }
    }
    let mut stem: String = base
        .trim_matches(['.', '_', '-'])
        .chars()
        .take(64)
        .collect();
    if stem.is_empty() {
        stem = format!("{kind}_user");
    }
    let mut hash = Blake2sVar::new(6).expect("valid Blake2s digest size");
    hash.update(format!("{kind}:{sub}").as_bytes());
    let mut out = [0u8; 6];
    hash.finalize_variable(&mut out).expect("six-byte buffer");
    format!(
        "{stem}_{}",
        out.iter().map(|v| format!("{v:02x}")).collect::<String>()
    )
}
fn names(kind: &str, claims: &Value, email: &str) -> (String, String) {
    let label = if kind == "apple" { "Apple" } else { "Google" };
    let given = text(claims, "given_name");
    let family = text(claims, "family_name");
    let (family, given) = if given.is_some() || family.is_some() {
        (
            family.unwrap_or(label).into(),
            given.unwrap_or("User").into(),
        )
    } else if let Some(full) = text(claims, "name") {
        let words = full.split_whitespace().collect::<Vec<_>>();
        if words.len() > 1 {
            (words[0].into(), words[1..].join(" "))
        } else {
            (label.into(), full.into())
        }
    } else {
        (
            label.to_owned(),
            email.split('@').next().unwrap_or("User").into(),
        )
    };
    (
        family.chars().take(50).collect(),
        given.chars().take(50).collect(),
    )
}
async fn login(
    app: &App,
    peer: SocketAddr,
    h: HeaderMap,
    input: SocialInput,
    kind: &str,
) -> Result<Response, Error> {
    local::enabled(app)?;
    let browser = local::browser(&h);
    if browser && !app.settings.local.legacy_browser {
        return Err(err(410, json!("use_bff_auth_endpoint")));
    }
    let (binding, base) = bff::binding(app, &h, peer).await?;
    let mut claims = app.settings.social.verify(app, kind, &input).await?;
    for (k, v) in [
        ("name", &input.display_name),
        ("given_name", &input.given_name),
        ("family_name", &input.family_name),
        ("device_lang", &input.device_lang),
    ] {
        if let Some(value) = v
            && (text(&claims, k).is_none() || k == "device_lang")
        {
            claims[k] = json!(value);
        }
    }
    let sub = text(&claims, "sub").ok_or_else(internal)?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(format!("identity:{kind}:{sub}"))
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    let existing:Option<(i32,String,Uuid)>=sqlx::query_as("SELECT u.id,u.status,u.tenant_id FROM users u JOIN user_identities i ON u.id=i.user_id WHERE i.provider=$1 AND i.provider_user_id=$2").bind(kind).bind(sub).fetch_optional(&mut *tx).await.map_err(|_|internal())?;
    let tenant = binding["tenant_id"]
        .as_str()
        .and_then(|s| s.parse::<Uuid>().ok())
        .ok_or_else(internal)?;
    if let Some((uid, s, t)) = existing {
        if s != "active" {
            return Err(status(&s));
        }
        if t != tenant {
            return Err(err(
                403,
                json!({"code":"tenant_access_denied","message":"This account does not belong to this deployment."}),
            ));
        }
        tx.commit().await.map_err(|_| internal())?;
        let mut con = app
            .redis
            .get_multiplexed_async_connection()
            .await
            .map_err(|_| internal())?;
        let pair = local::tokens::issue_for_id(app, &mut con, &binding, &base, uid).await?;
        return local::response(app, pair, browser);
    }
    let email = text(&claims, "email")
        .ok_or_else(|| {
            err(
                400,
                json!("Provider account did not return an email address"),
            )
        })?
        .to_lowercase();
    let collision: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM user_profiles WHERE email=$1)")
            .bind(&email)
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| internal())?;
    if collision {
        return Err(err(
            409,
            json!({"code":"account_link_required","message":"Please login with your existing account and link this provider."}),
        ));
    }
    validate_consent(&mut tx, &input.consent).await?;
    let user = username(kind, sub, &email);
    let conflict = |e: sqlx::Error| {
        if e.as_database_error()
            .and_then(|v| v.code())
            .is_some_and(|c| c == "23505")
        {
            err(409, json!("OAuth account creation conflict"))
        } else {
            internal()
        }
    };
    let uid:i32=sqlx::query_scalar("INSERT INTO users(username,password_hash,role,status,email_verified_at,tenant_id,created_at,updated_at) VALUES($1,'oauth_disabled:provider-only','user','pending_admin_approval',now(),$2,now(),now()) RETURNING id").bind(user).bind(tenant).fetch_one(&mut *tx).await.map_err(conflict)?;
    let (family, given) = names(kind, &claims, &email);
    sqlx::query("INSERT INTO user_profiles(user_id,family_name,given_name,email,updated_at) VALUES($1,$2,$3,$4,now())").bind(uid).bind(family).bind(given).bind(email).execute(&mut *tx).await.map_err(conflict)?;
    store_identity(&mut tx, uid, kind, &claims).await?;
    store_consent(&mut tx, uid, &input.consent, None, None).await?;
    tx.commit().await.map_err(|_| internal())?;
    Err(status("pending_admin_approval"))
}
async fn callback(req: axum::extract::Request) -> Result<Response, Error> {
    let (parts, body) = req.into_parts();
    let form = if parts.method == axum::http::Method::POST {
        Some(
            axum::body::to_bytes(body, 65536)
                .await
                .map_err(|_| err(413, json!("request_too_large")))?,
        )
    } else {
        None
    };
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.extend_pairs(url::form_urlencoded::parse(
        parts.uri.query().unwrap_or_default().as_bytes(),
    ));
    if let Some(bytes) = form {
        query.extend_pairs(url::form_urlencoded::parse(&bytes));
    }
    let query = query.finish();
    let fragment = if query.is_empty() {
        query
    } else {
        format!("?{query}")
    };
    let location = format!(
        "intent://callback{fragment}#Intent;package=com.changdar.visionnaire;scheme=signinwithapple;end"
    );
    Ok((
        StatusCode::FOUND,
        [(axum::http::header::LOCATION, location)],
    )
        .into_response())
}
