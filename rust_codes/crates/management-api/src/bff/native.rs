//! OAuth code exchange for the gateway's registered native clients.
use super::*;
use crate::identity::local::{self, tokens};
use axum::{
    Router,
    body::Bytes,
    extract::Query,
    routing::{get, post},
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::{RngCore, rngs::OsRng};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use subtle::ConstantTimeEq;
use url::Url;

type Params = BTreeMap<String, String>;
fn invalid(s: &str) -> Error {
    err(400, json!(s))
}
pub fn routes() -> Router<App> {
    Router::new()
        .route("/oauth/authorize", get(authorize))
        .route("/oauth/token", post(token))
        .route("/oauth/revoke", post(revoke))
}
fn clients() -> Result<BTreeMap<String, Vec<String>>, Error> {
    let raw = crate::settings::opt("OAUTH_NATIVE_CLIENTS_JSON", "");
    if !raw.trim().is_empty() {
        return serde_json::from_str(&raw).map_err(|_| internal());
    }
    let redirect = "com.changdar.visionnaire:/oauth2redirect";
    Ok(["visionnaire-ios", "visionnaire-android"]
        .map(|id| (id.into(), vec![redirect.into()]))
        .into())
}
fn client(id: &str, redirect: &str) -> Result<(), Error> {
    if clients()?
        .get(id)
        .is_some_and(|urls| urls.iter().any(|u| u == redirect))
    {
        Ok(())
    } else {
        Err(invalid("invalid_oauth_client"))
    }
}
fn pkce(text: &str, verifier: bool) -> bool {
    (43..=128).contains(&text.len())
        && text.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b"-_".contains(&b) || (verifier && b".~".contains(&b))
        })
}
#[derive(Deserialize)]
struct Authorize {
    response_type: String,
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    code_challenge_method: String,
    state: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    user_id: i32,
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
}
async fn authorize(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<Authorize>,
) -> Result<Response, Error> {
    client(&q.client_id, &q.redirect_uri)?;
    local::enabled(&app)?;
    if q.response_type != "code" || q.code_challenge_method != "S256" {
        return Err(invalid("pkce_s256_required"));
    }
    if !pkce(&q.code_challenge, false) {
        return Err(invalid("invalid_code_challenge"));
    }
    let (mut con, s, _, _) = current(&app, &headers, peer).await.map_err(|e| {
        if e.0.as_u16() == 401 {
            err(401, json!("login_required"))
        } else {
            e
        }
    })?;
    let id = s.data["user"]["id"]
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| err(401, json!("login_required")))?;
    let mut target = Url::parse(&q.redirect_uri).map_err(|_| invalid("invalid_oauth_client"))?;
    let mut entropy = [0u8; 32];
    OsRng.fill_bytes(&mut entropy);
    let code = URL_SAFE_NO_PAD.encode(entropy);
    let record = Record {
        user_id: id,
        client_id: q.client_id,
        redirect_uri: q.redirect_uri,
        code_challenge: q.code_challenge,
    };
    let ttl = crate::settings::number("OAUTH_CODE_TTL_SECONDS", 120, 1, u32::MAX as u64)
        .map_err(|_| internal())?;
    let saved: Option<String> = redis::cmd("SET")
        .arg(format!("oauth:authorization-code:{}", digest(&code)))
        .arg(serde_json::to_string(&record).map_err(|_| internal())?)
        .arg("NX")
        .arg("EX")
        .arg(ttl)
        .query_async(&mut con)
        .await
        .map_err(|_| service())?;
    if saved.is_none() {
        return Err(service());
    }
    target.query_pairs_mut().append_pair("code", &code);
    if let Some(state) = q.state.filter(|s| !s.is_empty()) {
        target.query_pairs_mut().append_pair("state", &state);
    }
    let mut r = Redirect::temporary(target.as_str()).into_response();
    *r.status_mut() = axum::http::StatusCode::FOUND;
    Ok(r)
}
fn parameters(h: &HeaderMap, body: &[u8]) -> Result<Params, Error> {
    if h.get("content-type")
        .and_then(|s| s.to_str().ok())
        .is_some_and(|s| s.to_ascii_lowercase().contains("application/json"))
    {
        serde_json::from_slice(body).map_err(|_| invalid("invalid_request"))
    } else {
        Ok(url::form_urlencoded::parse(body).into_owned().collect())
    }
}
fn required<'a>(p: &'a Params, k: &str, code: &str) -> Result<&'a str, Error> {
    p.get(k)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(code))
}
async fn token(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, Error> {
    local::enabled(&app)?;
    let p = parameters(&headers, &body)?;
    let (binding, base) = binding(&app, &headers, peer).await?;
    let pair = match required(&p, "grant_type", "invalid_request")? {
        "authorization_code" => {
            let client_id = required(&p, "client_id", "invalid_client")?;
            let uri = required(&p, "redirect_uri", "invalid_grant")?;
            client(client_id, uri)?;
            let v = required(&p, "code_verifier", "invalid_grant")?;
            if !pkce(v, true) {
                return Err(invalid("invalid_grant"));
            }
            let code = required(&p, "code", "invalid_grant")?;
            let mut con = app
                .redis
                .get_multiplexed_async_connection()
                .await
                .map_err(|_| service())?;
            let raw: Option<String> = redis::cmd("GETDEL")
                .arg(format!("oauth:authorization-code:{}", digest(code)))
                .query_async(&mut con)
                .await
                .map_err(|_| service())?;
            let r: Record = raw
                .and_then(|s| serde_json::from_str(&s).ok())
                .ok_or_else(|| invalid("invalid_grant"))?;
            let proof = URL_SAFE_NO_PAD.encode(Sha256::digest(v.as_bytes()));
            if r.client_id != client_id
                || r.redirect_uri != uri
                || !bool::from(r.code_challenge.as_bytes().ct_eq(proof.as_bytes()))
            {
                return Err(invalid("invalid_grant"));
            }
            tokens::issue_for_id(&app, &mut con, &binding, &base, r.user_id).await?
        }
        "refresh_token" => {
            if !clients()?.contains_key(required(&p, "client_id", "invalid_oauth_client")?) {
                return Err(invalid("invalid_oauth_client"));
            }
            tokens::rotate(
                &app,
                required(&p, "refresh_token", "invalid_grant")?,
                &binding,
                &base,
            )
            .await?
        }
        _ => return Err(invalid("unsupported_grant_type")),
    };
    Ok(Json(
        json!({"access_token":pair["access_token"],"refresh_token":pair["refresh_token"],"expires_in":900,"token_type":"Bearer","deployment":binding}),
    ))
}
async fn revoke_media(app: &App, token: &str) -> Result<(), Error> {
    let parent = format!("native:{}", digest(token));
    let mut con = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| service())?;
    redis::Script::new("for _,k in ipairs(redis.call('SMEMBERS',KEYS[1])) do local v=redis.call('GET',k); if v then redis.call('DEL','media:public:'..cjson.decode(v).id) end; redis.call('DEL',k) end; return redis.call('DEL',KEYS[1])")
        .key(format!("media:parent:{}",digest(&parent))).invoke_async::<i32>(&mut con).await.map_err(|_|service())?;
    Ok(())
}
async fn revoke(
    State(app): State<App>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<axum::http::StatusCode, Error> {
    let p = parameters(&headers, &body)?;
    if p.keys()
        .any(|k| !matches!(k.as_str(), "token" | "token_type_hint"))
    {
        return Err(invalid("invalid_request"));
    }
    if let Some(t) = p.get("token").filter(|s| !s.is_empty()) {
        if p.get("token_type_hint")
            .is_some_and(|hint| hint == "access_token")
        {
            tokens::logout(&app, &format!("Bearer {t}"), None).await?
        } else {
            tokens::logout(&app, "", Some(t)).await?
        }
        revoke_media(&app, t).await?;
    }
    if let Some(a) = headers.get("authorization").and_then(|v| v.to_str().ok())
        && let Some((_, t)) = a
            .split_once(' ')
            .filter(|(s, t)| s.eq_ignore_ascii_case("bearer") && !t.is_empty())
    {
        tokens::logout(&app, a, None).await?;
        revoke_media(&app, t).await?;
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}
