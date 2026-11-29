use crate::{App, Error, digest, err, internal, registry::now};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use redis::{AsyncCommands, aio::MultiplexedConnection};
use serde_json::{Value, json};
use uuid::Uuid;

fn invalid(kind: &str) -> Error {
    err(401, json!(format!("Invalid {kind} token")))
}
fn aud(binding: &Value) -> String {
    format!(
        "construction-hazard-detection:deployment:{}",
        binding["deployment_id"].as_str().unwrap_or_default()
    )
}
fn conflict() -> Error {
    err(
        409,
        json!({"code":"deployment_configuration_changed","message":"Deployment configuration changed; sign in again."}),
    )
}
fn family_revoked(family: &str) -> String {
    format!("oauth:refresh-family-revoked:{family}")
}
fn key(token: &str) -> String {
    format!("oauth:refresh-state:{}", digest(token))
}
fn snapshot_key(name: &str) -> String {
    format!("construction-hazard-detection:user_cache:{name}")
}
fn prefix(name: &str) -> String {
    format!("construction-hazard-detection:sessions:{}", digest(name))
}
pub fn verify(
    app: &App,
    token: &str,
    kind: &str,
    binding: Option<(&Value, &str)>,
    expiration: bool,
) -> Result<Value, Error> {
    if app.settings.local.key.is_empty() {
        return Err(invalid(kind));
    }
    let mut valid = Validation::new(Algorithm::HS256);
    valid.leeway = 0;
    valid.validate_nbf = true;
    valid.set_required_spec_claims(&["exp", "iat", "iss", "aud", "sub"]);
    if let Some((b, url)) = binding {
        valid.set_issuer(&[url]);
        valid.set_audience(&[aud(b)]);
    } else {
        valid.validate_aud = false;
        valid.validate_exp = expiration;
    }
    let v = decode::<Value>(
        token,
        &DecodingKey::from_secret(app.settings.local.key.as_bytes()),
        &valid,
    )
    .map_err(|_| invalid(kind))?
    .claims;
    let s = &v["subject"];
    if v["token_use"] != kind
        || v["iat"].as_u64().is_none_or(|t| t > now())
        || v["sub"].as_str().is_none_or(|v| v.is_empty())
        || s["username"] != v["sub"]
    {
        return Err(invalid(kind));
    }
    if kind == "access"
        && (v["jti"].as_str().is_none_or(|v| v.is_empty())
            || s["jti"] != v["jti"]
            || s["user_id"].as_i64().is_none())
    {
        return Err(invalid(kind));
    }
    if kind == "refresh"
        && ["family_id", "token_id"]
            .iter()
            .any(|k| s[k].as_str().is_none_or(|s| s.is_empty()))
    {
        return Err(invalid(kind));
    }
    if let Some((b, _)) = binding {
        if ["tenant_id", "deployment_id", "config_revision"]
            .iter()
            .any(|k| s[k] != b[k])
        {
            return Err(conflict());
        }
    }
    Ok(v)
}
pub async fn epochs(
    con: &mut MultiplexedConnection,
    name: &str,
) -> Result<(String, String), Error> {
    let p = prefix(name);
    let (a, b): (Option<String>, Option<String>) = redis::cmd("MGET")
        .arg(format!("{p}:session-epoch"))
        .arg(format!("{p}:access-epoch"))
        .query_async(con)
        .await
        .map_err(|_| internal())?;
    Ok((
        a.unwrap_or_else(|| "0".into()),
        b.unwrap_or_else(|| "0".into()),
    ))
}
pub async fn issue(
    app: &App,
    con: &mut MultiplexedConnection,
    b: &Value,
    base: &str,
    snapshot: &Value,
    epochs: (String, String),
    previous: Option<&str>,
    family: Option<&str>,
) -> Result<Value, Error> {
    let user = &snapshot["db_user"];
    let name = user["username"].as_str().ok_or_else(internal)?;
    let family = family
        .map(String::from)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let jti = Uuid::new_v4().to_string();
    let t = now();
    let exp = t + 900;
    let sign = |kind: &str, mut s: Value, ttl: u64| {
        for k in ["tenant_id", "deployment_id", "config_revision"] {
            s[k] = b[k].clone()
        }
        let mut claims = json!({"sub":name,"subject":s,"token_use":kind,"aud":aud(b),"iss":base,"iat":t,"exp":t+ttl});
        if kind == "access" {
            claims["jti"] = json!(jti)
        }
        encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(app.settings.local.key.as_bytes()),
        )
        .map_err(|_| internal())
    };
    let access = sign(
        "access",
        json!({"username":name,"user_id":user["id"],"role":user["role"],"jti":jti,"features":snapshot["feature_names"]}),
        900,
    )?;
    let refresh = sign(
        "refresh",
        json!({"username":name,"family_id":family,"token_id":Uuid::new_v4()}),
        2592000,
    )?;
    let p = prefix(name);
    let sk = format!("{p}:session-epoch");
    let ak = format!("{p}:access-epoch");
    let fk = family_revoked(&family);
    let record =
        json!({"username":name,"family":family,"status":"active","session_epoch":epochs.0});
    let mut access_record = record.clone();
    for (k, v) in [
        ("access_epoch", json!(epochs.1)),
        ("jti", json!(jti)),
        ("exp", json!(exp)),
        ("skey", json!(sk)),
        ("akey", json!(ak)),
        ("fkey", json!(fk)),
    ] {
        access_record[k] = v;
    }
    let script = redis::Script::new(include_str!("register.lua"));
    let result: i32 = script
        .key(key(&refresh))
        .key(format!("auth:local:access:{}", digest(&jti)))
        .key(format!("{p}:access"))
        .key(&fk)
        .key(sk)
        .key(ak)
        .key(key(previous.unwrap_or(&refresh)))
        .key(snapshot_key(name))
        .arg(&epochs.0)
        .arg(&epochs.1)
        .arg(record.to_string())
        .arg(2592000)
        .arg(access_record.to_string())
        .arg(900)
        .arg(if previous.is_some() {
            "rotate"
        } else {
            "issue"
        })
        .arg(name)
        .arg(&family)
        .arg(snapshot.to_string())
        .invoke_async(con)
        .await
        .map_err(|_| internal())?;
    if result != 1 {
        return Err(if previous.is_some() {
            err(401, json!("Refresh token reused"))
        } else {
            err(401, json!("Session changed"))
        });
    }
    Ok(
        json!({"access_token":access,"refresh_token":refresh,"feature_names":snapshot["feature_names"],"deployment":b}),
    )
}
async fn revoke(
    con: &mut MultiplexedConnection,
    name: &str,
    family: &str,
    all: bool,
) -> Result<(), Error> {
    redis::Script::new("redis.call('SET',KEYS[1],'1','EX',2592000); if ARGV[1]=='1' then redis.call('INCR',KEYS[2]) end; return 1")
        .key(family_revoked(family)).key(format!("{}:access-epoch",prefix(name))).arg(if all{1}else{0}).invoke_async::<i32>(con).await.map_err(|_|internal())?;
    Ok(())
}
pub async fn rotate(app: &App, token: &str, b: &Value, base: &str) -> Result<Value, Error> {
    super::enabled(app)?;
    let claims = verify(app, token, "refresh", Some((b, base)), true)?;
    let name = claims["sub"].as_str().ok_or_else(internal)?;
    let family = claims["subject"]["family_id"]
        .as_str()
        .ok_or_else(internal)?;
    let mut con = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| internal())?;
    let state: Option<String> = redis::Script::new(include_str!("check_refresh.lua"))
        .key(key(token))
        .key(family_revoked(family))
        .key(format!("{}:session-epoch", prefix(name)))
        .arg(name)
        .arg(family)
        .invoke_async(&mut con)
        .await
        .map_err(|_| internal())?;
    if state.is_none() {
        revoke(&mut con, name, family, true).await?;
        return Err(err(401, json!("Refresh token reused")));
    }
    let epochs = epochs(&mut con, name).await?;
    let raw: Option<String> = con.get(snapshot_key(name)).await.map_err(|_| internal())?;
    let snapshot: Value = raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .ok_or_else(|| err(401, json!("Refresh token not recognised")))?;
    let u = &snapshot["db_user"];
    if u["status"] != "active" || u["username"] != name {
        return Err(err(401, json!("Refresh token not recognised")));
    }
    if u["tenant_id"] != b["tenant_id"] {
        return Err(conflict());
    }
    issue(
        app,
        &mut con,
        b,
        base,
        &snapshot,
        epochs,
        Some(token),
        Some(family),
    )
    .await
}
pub async fn logout(app: &App, authorization: &str, refresh: Option<&str>) -> Result<(), Error> {
    let verified = authorization
        .split_once(' ')
        .filter(|(s, _)| s.eq_ignore_ascii_case("bearer"))
        .and_then(|(_, t)| verify(app, t, "access", None, false).ok());
    let refresh = refresh.and_then(|t| verify(app, t, "refresh", None, false).ok());
    if verified.is_none() && refresh.is_none() {
        return Ok(());
    }
    let mut con = app
        .redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| internal())?;
    if let Some(v) = &verified {
        let ttl = v["exp"].as_u64().unwrap_or(0).saturating_sub(now());
        if ttl > 0 {
            let _: () = con
                .set_ex(
                    format!(
                        "auth:access-revoked:{}",
                        digest(v["jti"].as_str().ok_or_else(internal)?)
                    ),
                    "1",
                    ttl,
                )
                .await
                .map_err(|_| internal())?;
        }
    }
    if let Some(v) = refresh {
        revoke(
            &mut con,
            v["sub"].as_str().ok_or_else(internal)?,
            v["subject"]["family_id"].as_str().ok_or_else(internal)?,
            verified.is_none(),
        )
        .await?
    }
    Ok(())
}

pub(crate) async fn issue_for_id(
    app: &App,
    con: &mut MultiplexedConnection,
    binding: &Value,
    base: &str,
    id: i32,
) -> Result<Value, Error> {
    let name: String = sqlx::query_scalar("SELECT username FROM users WHERE id=$1")
        .bind(id)
        .fetch_optional(&app.db)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| err(400, json!("invalid_grant")))?;
    let epochs = epochs(con, &name).await?;
    let snapshot:Value=sqlx::query_scalar("SELECT jsonb_build_object('db_user',jsonb_build_object('username',username,'id',id,'status',status,'tenant_id',tenant_id,'group_id',group_id,'role',role),'feature_names',coalesce((SELECT jsonb_agg(f.feature_name ORDER BY f.id) FROM group_features gf JOIN features f ON f.id=gf.feature_id WHERE gf.group_id=u.group_id),'[]')) FROM users u WHERE id=$1 AND username=$2 AND status='active' AND tenant_id=$3")
                .bind(id).bind(name).bind(binding["tenant_id"].as_str().and_then(|s|s.parse::<Uuid>().ok())).fetch_optional(&app.db).await.map_err(|_|internal())?.ok_or_else(||err(400,json!("invalid_grant")))?;
    let mut pair = issue(app, con, binding, base, &snapshot, epochs, None, None).await?;
    let u = &snapshot["db_user"];
    for (key, field) in [
        ("username", "username"),
        ("user_id", "id"),
        ("role", "role"),
        ("group_id", "group_id"),
    ] {
        if !u[field].is_null() {
            pair[key] = u[field].clone();
        }
    }
    Ok(pair)
}
