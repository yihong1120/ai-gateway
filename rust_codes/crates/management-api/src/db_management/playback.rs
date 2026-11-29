use crate::{App, Error, bff, digest, err, identity::local::actor, internal, registry::now};
use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri},
    routing::{delete, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, net::SocketAddr};
use url::Url;

const BASE: &str = "/hazard/api/db_management/api/playback";
pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/api/playback/sessions", post(create))
        .route("/api/playback/walls", post(create))
        .route("/api/playback/sessions/renew", post(renew))
        .route("/api/playback/sessions/{id}", delete(revoke))
}
fn problem(code: u16, msg: &str) -> Error {
    err(code, json!(msg))
}
fn bad() -> Error {
    problem(422, "invalid_playback_request")
}
fn invalid_upstream() -> Error {
    problem(502, "invalid_streaming_upstream_response")
}
fn unavailable() -> Error {
    problem(503, "host_integration_not_configured")
}

async fn settings(app: &App) -> Result<(String, u64), Error> {
    let base = match std::env::var("PLAYBACK_STREAMING_API_URL") {
        Ok(s) => s,
        Err(_) => {
            let companion:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_attribute WHERE attrelid=to_regclass('sites') AND attname='recipient_revision' AND NOT attisdropped)").fetch_one(&app.db).await.map_err(|_|unavailable())?;
            if !companion {
                return Err(unavailable());
            }
            "http://127.0.0.1:8800".into()
        }
    };
    let url = Url::parse(&base).map_err(|_| unavailable())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(unavailable());
    }
    let ttl = crate::settings::number("MEDIA_SESSION_TTL_SECONDS", 600, 300, 900)
        .map_err(|_| unavailable())?;
    Ok((base.trim_end_matches('/').into(), ttl))
}
struct Principal {
    user: Value,
    token: String,
    parent: String,
    platform: &'static str,
}
async fn principal(app: &App, mut h: HeaderMap, peer: SocketAddr) -> Result<Principal, Error> {
    if let Some((scheme, bearer)) = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split_once(' '))
        && scheme.eq_ignore_ascii_case("Bearer")
        && !bearer.trim().is_empty()
    {
        let token = bearer.trim().to_owned();
        let user = actor(app, &h, peer).await?;
        let id = user["id"].as_i64().ok_or_else(internal)?;
        return Ok(Principal {
            user,
            token,
            parent: format!("native:user:{id}"),
            platform: "native",
        });
    }
    let (token, parent) = bff::playback_credentials(app, &h, peer).await?;
    h.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| internal())?,
    );
    let user = actor(app, &h, peer).await?;
    Ok(Principal {
        user,
        token,
        parent,
        platform: "web",
    })
}
#[derive(Deserialize)]
struct Create {
    site: String,
    camera: Option<String>,
    cameras: Option<Vec<String>>,
    profile: Option<String>,
    language: Option<String>,
    transport: Option<String>,
    session_id: Option<String>,
}
#[derive(Deserialize)]
struct Renew {
    id: String,
}
fn nonce<const N: usize>() -> String {
    let mut buffer = [0u8; N];
    OsRng.fill_bytes(&mut buffer);
    URL_SAFE_NO_PAD.encode(buffer)
}
fn language(value: Option<&str>) -> &'static str {
    let locale = value
        .unwrap_or("en")
        .trim()
        .replace('_', "-")
        .to_ascii_lowercase();
    match locale.as_str() {
        "zh" | "zh-hant" | "zh-tw" | "zh-hk" | "zh-mo" => "zh-TW",
        "zh-hans" | "zh-cn" | "zh-sg" => "zh-CN",
        "jp" => "ja",
        other => match other.split('-').next().unwrap_or("en") {
            "ja" => "ja",
            "vi" => "vi",
            "id" => "id",
            "fr" => "fr",
            "th" => "th",
            _ => "en",
        },
    }
}
fn demand(site: &str, camera: &str, profile: &str, wall: bool, lang: Option<&str>) -> String {
    let path = format!(
        "hazard_{}_{}{}",
        URL_SAFE_NO_PAD.encode(site),
        URL_SAFE_NO_PAD.encode(camera),
        if wall { "_preview" } else { "" }
    );
    if profile == "clean" {
        format!("media_clean_demand:{path}")
    } else {
        format!(
            "media_overlay_demand:{path}:{}",
            URL_SAFE_NO_PAD.encode(language(lang))
        )
    }
}
fn signed_url(value: &str, token: &str) -> Result<String, Error> {
    let (base, fragment) = value
        .split_once('#')
        .map_or((value, None), |(a, b)| (a, Some(b)));
    let (path, query) = base.split_once('?').unwrap_or((base, ""));
    if path.starts_with("//") || path.contains('\\') || path.chars().any(char::is_control) {
        return Err(invalid_upstream());
    }
    if let Ok(u) = Url::parse(path)
        && (!matches!(u.scheme(), "http" | "https")
            || u.host().is_none()
            || !u.username().is_empty()
            || u.password().is_some())
    {
        return Err(invalid_upstream());
    }
    let mut pairs = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if !matches!(k.as_ref(), "mt" | "media_token") {
            pairs.append_pair(&k, &v);
        }
    }
    pairs.append_pair("mt", token);
    let mut output = format!("{path}?{}", pairs.finish());
    if let Some(f) = fragment {
        output.push('#');
        output.push_str(f);
    }
    Ok(output)
}
fn sign(mut item: Value, token: &str) -> Result<Value, Error> {
    let media = signed_url(item["media_hls_url"].as_str().unwrap_or(""), token)?;
    item["media_hls_url"] = json!(media);
    if let Some(url) = item["playback_url"].as_str().filter(|s| !s.is_empty()) {
        let url = signed_url(url, token)?;
        item["playback_url"] = json!(url);
        item["hls_url"] = json!(url);
    } else {
        item["hls_url"] = json!(media);
    }
    Ok(item)
}
async fn create(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    uri: Uri,
    Json(v): Json<Create>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let (base, ttl) = settings(&app).await?;
    let who = principal(&app, h, peer).await?;
    let wall = uri.path().ends_with("/walls");
    let profile = v.profile.as_deref().unwrap_or("overlay");
    if v.site.is_empty()
        || !matches!(profile, "clean" | "overlay")
        || v.transport.as_ref().is_some_and(|t| t != "hls")
    {
        return Err(bad());
    }
    let camera = v.camera.as_deref().unwrap_or("");
    let mut cameras = v.cameras.unwrap_or_default();
    let mut options = json!({"label":v.site,"profile":profile,"rendition":if wall{"preview"}else{"detail"},"language":v.language,"transport":"hls"});
    if wall {
        if cameras.len() > 16
            || cameras.iter().any(|s| s.trim().is_empty())
            || cameras.iter().collect::<HashSet<_>>().len() != cameras.len()
        {
            return Err(bad());
        }
        if !cameras.is_empty() {
            let items: Vec<_> = cameras
                .iter()
                .map(|k| {
                    let mut item = options.clone();
                    item["key"] = json!(k);
                    item
                })
                .collect();
            options.as_object_mut().unwrap().remove("label");
            options["streams"] = json!(items);
        }
    } else {
        if camera.is_empty() {
            return Err(bad());
        }
        cameras = vec![camera.to_owned()];
        options["key"] = json!(camera);
        options["session_id"] = json!(v.session_id);
    }
    let target = if wall {
        "stream-playback/batch"
    } else {
        "stream-playback"
    };
    let res = app
        .http
        .post(format!("{base}/{target}"))
        .bearer_auth(&who.token)
        .json(&options)
        .send()
        .await
        .map_err(|_| problem(502, "streaming_upstream_unavailable"))?;
    let status = res.status();
    if !status.is_success() {
        if status.is_redirection() {
            return Err(invalid_upstream());
        }
        let detail: Value = res
            .json()
            .await
            .unwrap_or(json!("streaming_upstream_error"));
        return Err(err(
            status.as_u16(),
            detail.get("detail").cloned().unwrap_or(detail),
        ));
    }
    let data: Value = res.json().await.map_err(|_| invalid_upstream())?;
    let mut items = if wall {
        if data["max_streams"].as_i64().is_none() {
            return Err(invalid_upstream());
        }
        data["items"]
            .as_array()
            .ok_or_else(invalid_upstream)?
            .clone()
    } else {
        vec![data.clone()]
    };
    if items.is_empty() {
        return Err(problem(404, "cameras_not_found"));
    }
    let token = nonce::<32>();
    let public = nonce::<12>();
    let mut scope = Vec::new();
    let mut descriptors = json!({});
    let mut signed = Vec::new();
    for item in items.drain(..) {
        let key = item["key"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid_upstream)?;
        let id = item["session_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid_upstream)?;
        if item["label"] != v.site
            || (!cameras.is_empty() && !cameras.iter().any(|k| k == key))
            || item["profile"] != profile
            || item["rendition"] != if wall { "preview" } else { "detail" }
            || !item.as_object().is_some_and(|obj| {
                obj.get("language")
                    .is_some_and(|v| v.is_null() || v.is_string())
            })
        {
            return Err(invalid_upstream());
        }
        if !scope.iter().any(|k| k == key) {
            scope.push(key.to_owned());
        }
        descriptors[id] = json!({"label":v.site,"stream_name":key,"profile":item["profile"],"rendition":item["rendition"],"language":item["language"]});
        signed.push(sign(item, &token)?);
    }
    let lang = signed
        .iter()
        .find_map(|s| s["language"].as_str())
        .or(v.language.as_deref());
    let demands: Vec<_> = scope
        .iter()
        .map(|key| demand(&v.site, key, profile, wall, lang))
        .collect();
    let at = now();
    let mut media = json!({"id":public,"user_id":who.user["id"],"username":who.user["username"],"site":v.site,"camera":if scope.len()==1{Some(&scope[0])}else{None},
        "cameras":scope,"scope":if scope.len()==1{"camera"}else{"batch"},"profile":profile,"parent":who.parent,"platform":who.platform,"user_active":true,
        "created_at":at,"expires_at":at+ttl,"quality":if wall{"preview"}else{"detail"},"purpose":"playback","demand_keys":demands,"playback_sessions":descriptors});
    if let Some(l) = lang.filter(|s| !s.is_empty()) {
        media["language"] = json!(l);
    }
    let token_key = format!("media:session:{}", digest(&token));
    let parent_key = format!("media:parent:{}", digest(&who.parent));
    let mut conn = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| internal())?;
    let mut pipe = redis::pipe();
    pipe.atomic()
        .set_ex(&token_key, media.to_string(), ttl)
        .ignore()
        .set_ex(format!("media:public:{public}"), &token_key, ttl)
        .ignore()
        .sadd(&parent_key, &token_key)
        .ignore()
        .expire(&parent_key, app.settings.session_ttl as i64)
        .ignore();
    for key in demands {
        pipe.set_ex(key, "1", ttl).ignore();
    }
    pipe.query_async::<()>(&mut conn)
        .await
        .map_err(|_| internal())?;
    let mut out = if wall {
        let tiles:Vec<_>=signed.iter().map(|item|{
            let mut tile=json!({"camera":item["key"],"title":item["key"],"detail_camera":item["key"],"preview_hls_url":item["hls_url"]});
            for f in ["stream_id","session_id","status","state","profile","language","overlay_ready","hls_url","playback_url"]{tile[f]=item[f].clone();}tile
        }).collect();
        json!({"mode":"multi_stream","layout":"responsive","quality":"preview","profile":profile,"count":tiles.len(),"max_streams":data["max_streams"],"items":tiles})
    } else {
        let mut item = signed.pop().unwrap();
        item["mode"] = json!("single");
        item["camera"] = json!(camera);
        item["title"] = json!(camera);
        item["quality"] = json!("detail");
        item
    };
    out["single_endpoint"] = json!(format!("{BASE}/sessions"));
    out["wall_endpoint"] = json!(format!("{BASE}/walls"));
    out["renew_endpoint"] = json!(format!("{BASE}/sessions/renew"));
    out["id"] = json!(public);
    out["site"] = json!(v.site);
    out["token_transport"] = json!("query");
    out["expires_in"] = json!(ttl);
    out["wall_endpoint"] = json!(format!("{BASE}/walls"));
    out["renew_endpoint"] = json!(format!("{BASE}/sessions/renew"));
    out["site"] = json!(v.site);
    out["token_transport"] = json!("query");
    out["id"] = json!(public);
    out["expires_in"] = json!(ttl);
    Ok((status, Json(out)))
}
async fn change(
    app: &App,
    h: HeaderMap,
    peer: SocketAddr,
    id: &str,
    action: &str,
) -> Result<Value, Error> {
    let (_, ttl) = settings(app).await?;
    let user = principal(app, h, peer).await?;
    let mut conn = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| internal())?;
    let data: Option<String> = redis::Script::new(include_str!("media_lease.lua"))
        .key(format!("media:public:{id}"))
        .key(format!("media:parent:{}", digest(&user.parent)))
        .arg(user.parent)
        .arg(action)
        .arg(now())
        .arg(ttl)
        .arg(id)
        .invoke_async(&mut conn)
        .await
        .map_err(|_| internal())?;
    let text = data.ok_or_else(|| {
        if action == "delete" {
            problem(404, "session_not_found")
        } else {
            problem(401, "expired_media_session")
        }
    })?;
    let v: Value = serde_json::from_str(&text).map_err(|_| internal())?;
    Ok(
        json!({"id":id,"mode":if v["scope"]=="batch"{"multi_stream"}else{"single"},"renew_endpoint":format!("{BASE}/sessions/renew"),"expires_in":ttl,"renewed":true,"hls_urls_changed":false}),
    )
}
async fn renew(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<Renew>,
) -> Result<Json<Value>, Error> {
    if v.id.is_empty() {
        return Err(bad());
    }
    Ok(Json(change(&app, h, peer, &v.id, "renew").await?))
}
async fn revoke(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, Error> {
    change(&app, h, peer, &id, "delete").await?;
    Ok(StatusCode::NO_CONTENT)
}
