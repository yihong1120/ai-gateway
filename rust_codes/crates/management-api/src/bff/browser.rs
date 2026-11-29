use super::*;
use crate::{identity::local, settings::opt};
use axum::extract::Query;
use rand::{RngCore, rngs::OsRng};
use redis::AsyncCommands;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;
fn secret(n: usize) -> String {
    let mut data = vec![0; n];
    OsRng.fill_bytes(&mut data);
    URL_SAFE_NO_PAD.encode(data)
}
fn return_to(raw: Option<&str>) -> &str {
    raw.map(str::trim)
        .filter(|s| {
            s.starts_with('/')
                && !s.starts_with("//")
                && !s.contains('\\')
                && !s.chars().any(char::is_control)
        })
        .unwrap_or("/")
}
pub(super) fn origin(app: &App, h: &HeaderMap) -> Result<(), Error> {
    let raw = h
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .trim_end_matches('/');
    if raw.is_empty()
        || !app
            .settings
            .origins
            .iter()
            .any(|s| s.trim_end_matches('/') == raw)
    {
        return Err(err(403, json!("invalid_origin")));
    }
    Ok(())
}
pub(super) fn check_csrf(app: &App, h: &HeaderMap, s: &Session) -> Result<(), Error> {
    origin(app, h)?;
    let token = h
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if token.is_empty()
        || !bool::from(
            token.as_bytes().ct_eq(
                s.data["csrf_secret"]
                    .as_str()
                    .unwrap_or_default()
                    .as_bytes(),
            ),
        )
    {
        return Err(err(403, json!("invalid_csrf_token")));
    }
    Ok(())
}
fn web_options(app: &App) -> Result<(Url, String), Error> {
    let s = &app.settings;
    let redirect = opt("OIDC_WEB_REDIRECT_URI", "");
    let fail = || err(503, json!("oidc_web_login_not_configured"));
    if s.verifier.is_none()
        || s.oidc_client.is_empty()
        || s.oidc_secret.is_empty()
        || s.token_url.is_empty()
        || redirect.is_empty()
    {
        return Err(fail());
    }
    let auth = Url::parse(&opt("OIDC_WEB_AUTHORIZATION_ENDPOINT", "")).map_err(|_| fail())?;
    Ok((auth, redirect))
}
#[derive(Deserialize)]
pub struct LoginQuery {
    return_to: Option<String>,
    idp_hint: Option<String>,
}
#[derive(Deserialize)]
pub struct Callback {
    state: Option<String>,
    code: Option<String>,
}
pub async fn start(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Query(q): Query<LoginQuery>,
) -> Result<Response, Error> {
    let (mut url, redirect) = web_options(&app)?;
    let hint = q
        .idp_hint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    if hint
        .as_deref()
        .is_some_and(|s| !matches!(s, "google" | "apple"))
    {
        return Err(err(400, json!("oidc_identity_provider_not_supported")));
    }
    let (deployment, _) = binding(&app, &h, peer).await?;
    let state = secret(32);
    let verifier = secret(64);
    let record = json!({"return_to":return_to(q.return_to.as_deref()),"code_verifier":verifier,"deployment":deployment});
    let mut con = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| service())?;
    let ttl =
        crate::settings::number("OIDC_STATE_TTL_SECONDS", 300, 60, 600).map_err(|_| internal())?;
    let _: () = con
        .set_ex(
            format!("bff:oidc:state:{}", digest(&state)),
            record.to_string(),
            ttl,
        )
        .await
        .map_err(|_| service())?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", app.settings.oidc_client.as_str()),
        (
            "code_challenge",
            &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        ),
        ("code_challenge_method", "S256"),
        ("redirect_uri", &redirect),
        ("response_type", "code"),
        ("scope", "openid profile email"),
        ("state", &state),
    ]);
    if let Some(hint) = hint {
        url.query_pairs_mut().append_pair("kc_idp_hint", &hint);
    }
    Ok(Redirect::temporary(url.as_str()).into_response())
}
async fn make_session(
    app: &App,
    pair: &Value,
    id: i32,
    provider: &str,
    binding: Value,
    features: Value,
) -> Result<(Session, Value), Error> {
    let user:Option<(String,String,Option<i32>,String,Option<String>,Option<String>)>=sqlx::query_as("SELECT u.username,u.role,u.group_id,u.status,p.given_name,p.family_name FROM users u LEFT JOIN user_profiles p ON p.user_id=u.id WHERE u.id=$1 AND u.status='active' AND u.tenant_id=$2")
        .bind(id).bind(binding["tenant_id"].as_str().and_then(|s|s.parse::<Uuid>().ok()).ok_or_else(internal)?).fetch_optional(&app.db).await.map_err(|_|internal())?;
    let (name, role, group, status, given, family) =
        user.ok_or_else(|| err(401, json!("user_not_found")))?;
    let display = [given, family]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let user = User {
        id: i64::from(id),
        username: name.clone(),
        role,
        status,
        group_id: group.map(i64::from),
        display_name: if display.is_empty() { name } else { display },
    };
    let cipher = app.settings.cipher.as_ref().ok_or_else(service)?;
    let access = pair["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(service)?;
    let refresh = pair["refresh_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(service)?;
    let id = secret(32);
    let key = format!("bff:session:{}", digest(&id));
    let mut data = json!({"auth_provider":provider,"session_id_hash":digest(&id),"user":user,"feature_names":features,"deployment":binding,
        "access_token_encrypted":cipher.encrypt(access.as_bytes()),"access_expires_at":unverified_exp(access),"refresh_token_encrypted":cipher.encrypt(refresh.as_bytes()),"refresh_expires_at":unverified_exp(refresh),
        "csrf_secret":secret(32),"created_at":now(),"updated_at":now(),"revoked":false});
    if provider == "oidc" {
        data["oidc_session_mode"] = json!("online_sso_v1");
    }
    let public =
        json!({"authenticated":true,"user":user,"feature_names":features,"deployment":binding});
    let raw = data.to_string();
    let mut con = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| service())?;
    let _: () = con
        .set_ex(&key, &raw, app.settings.session_ttl)
        .await
        .map_err(|_| service())?;
    Ok((Session { key, id, raw, data }, public))
}
pub async fn password_login(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(payload): Json<local::Login>,
) -> Result<Response, Error> {
    origin(&app, &h)?;
    let pair = local::authenticate(&app, &h, peer, payload).await?;
    let id = pair["user_id"]
        .as_i64()
        .and_then(|id| i32::try_from(id).ok())
        .ok_or_else(internal)?;
    let (s, public) = make_session(
        &app,
        &pair,
        id,
        "legacy",
        pair["deployment"].clone(),
        pair["feature_names"].clone(),
    )
    .await?;
    let mut con = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| service())?;
    roll(&app, &mut con, &s, public).await
}
pub async fn callback(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Query(q): Query<Callback>,
) -> Result<Response, Error> {
    let (_, redirect) = web_options(&app)?;
    let state = q
        .state
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err(400, json!("oidc_state_missing")))?;
    let mut con = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| service())?;
    let raw: Option<String> = redis::cmd("GETDEL")
        .arg(format!("bff:oidc:state:{}", digest(state)))
        .query_async(&mut con)
        .await
        .map_err(|_| service())?;
    let invalid = || err(400, json!("oidc_state_invalid"));
    let rec: Value = raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .ok_or_else(invalid)?;
    let v = rec["code_verifier"].as_str().ok_or_else(invalid)?;
    let code = q
        .code
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err(400, json!("oidc_authorization_failed")))?;
    let (b, _) = binding(&app, &h, peer).await?;
    if b != rec["deployment"] {
        return Err(err(409, json!("deployment_configuration_changed")));
    }
    let fail = || err(503, json!("oidc_token_exchange_failed"));
    let resp = app
        .http
        .post(&app.settings.token_url)
        .basic_auth(&app.settings.oidc_client, Some(&app.settings.oidc_secret))
        .form(&[
            ("code", code),
            ("code_verifier", v),
            ("grant_type", "authorization_code"),
            ("redirect_uri", &redirect),
        ])
        .send()
        .await
        .map_err(|_| fail())?;
    if !resp.status().is_success() {
        return Err(err(
            if resp.status().is_client_error() {
                401
            } else {
                503
            },
            json!("oidc_token_exchange_failed"),
        ));
    }
    let pair: Value = resp.json().await.map_err(|_| fail())?;
    let claims = app
        .settings
        .verifier
        .as_ref()
        .ok_or_else(fail)?
        .verify(pair["access_token"].as_str().ok_or_else(fail)?)
        .await
        .map_err(|_| err(401, json!("invalid_access_token")))?;
    let tenant: Uuid = b["tenant_id"]
        .as_str()
        .unwrap_or_default()
        .parse()
        .map_err(|_| internal())?;
    let linked:Option<(i32,Option<i32>)>=sqlx::query_as("SELECT u.id,u.group_id FROM users u JOIN user_identities i ON i.user_id=u.id WHERE u.tenant_id=$1 AND u.status='active' AND i.provider=$2 AND i.provider_user_id=$3")
        .bind(tenant).bind(opt("OIDC_IDENTITY_PROVIDER","keycloak")).bind(claims["sub"].as_str().ok_or_else(fail)?).fetch_optional(&app.db).await.map_err(|_|internal())?;
    let (id, group) = linked.ok_or_else(|| err(401, json!("invalid_access_token")))?;
    let features:Vec<String>=sqlx::query_scalar("SELECT f.feature_name FROM features f JOIN group_features gf ON gf.feature_id=f.id WHERE gf.group_id=$1").bind(group).fetch_all(&app.db).await.map_err(|_|internal())?;
    let (s, _) = make_session(&app, &pair, id, "oidc", b, json!(features)).await?;
    let mut res = Redirect::to(return_to(rec["return_to"].as_str())).into_response();
    let cookie = roll(&app, &mut con, &s, Value::Null).await?;
    res.headers_mut()
        .insert("set-cookie", cookie.headers()["set-cookie"].clone());
    Ok(res)
}
fn end_options(app: &App) -> Result<(Url, String), Error> {
    let fail = || err(503, json!("oidc_web_logout_not_configured"));
    let url = Url::parse(&opt("OIDC_WEB_END_SESSION_ENDPOINT", "")).map_err(|_| fail())?;
    let return_uri = opt("OIDC_WEB_POST_LOGOUT_REDIRECT_URI", "");
    if app.settings.verifier.is_none()
        || app.settings.oidc_client.is_empty()
        || return_uri.is_empty()
    {
        return Err(fail());
    }
    Ok((url, return_uri))
}
pub async fn end(State(app): State<App>, h: HeaderMap) -> Result<Response, Error> {
    let id = cookie(&h, &app.settings.cookie).ok_or_else(expired)?;
    let mut con = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| service())?;
    let s = read(&mut con, id).await?;
    check_csrf(&app, &h, &s)?;
    let bridge = if s.data["auth_provider"] == "oidc" {
        end_options(&app)?;
        let state = secret(32);
        let _: () = con
            .set_ex(format!("bff:oidc:logout:{}", digest(&state)), "1", 120)
            .await
            .map_err(|_| service())?;
        Some(format!("/bff/auth/oidc/logout?state={state}"))
    } else {
        let cipher = app.settings.cipher.as_ref().ok_or_else(service)?;
        let token = |field: &str| {
            cipher
                .decrypt(s.data[field].as_str().ok_or_else(service)?)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .ok_or_else(service)
        };
        local::tokens::logout(
            &app,
            &format!("Bearer {}", token("access_token_encrypted")?),
            Some(&token("refresh_token_encrypted")?),
        )
        .await?;
        None
    };
    let media = format!("media:parent:{}", digest(&s.key));
    let _:i32=redis::Script::new("for _,k in ipairs(redis.call('SMEMBERS',KEYS[2])) do local raw=redis.call('GET',k); if raw then local v=cjson.decode(raw); redis.call('DEL','media:public:'..v.id) end; redis.call('DEL',k) end; return redis.call('DEL',KEYS[1],KEYS[2],KEYS[3])")
        .key(&s.key).key(media).key(format!("{}:refresh-lock",s.key)).invoke_async(&mut con).await.map_err(|_|service())?;
    let mut r = Json(json!({"global_logout_url":bridge})).into_response();
    let cookie = format!(
        "{}=; Path=/; Max-Age=0; HttpOnly; SameSite=lax{}",
        app.settings.cookie,
        if app.settings.cookie_secure {
            "; Secure"
        } else {
            ""
        }
    );
    r.headers_mut().insert(
        "set-cookie",
        HeaderValue::from_str(&cookie).map_err(|_| internal())?,
    );
    Ok(r)
}
pub async fn end_redirect(
    State(app): State<App>,
    Query(q): Query<Callback>,
) -> Result<Response, Error> {
    let (mut url, return_uri) = end_options(&app)?;
    let mut con = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| service())?;
    let state = q.state.as_deref().unwrap_or_default();
    let result: Option<String> = redis::cmd("GETDEL")
        .arg(format!("bff:oidc:logout:{}", digest(state)))
        .query_async(&mut con)
        .await
        .map_err(|_| service())?;
    if result.as_deref() != Some("1") {
        return Err(err(400, json!("oidc_logout_state_invalid")));
    }
    url.query_pairs_mut()
        .append_pair("client_id", &app.settings.oidc_client)
        .append_pair("post_logout_redirect_uri", &return_uri);
    let mut res = Redirect::to(url.as_str()).into_response();
    res.headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    Ok(res)
}
