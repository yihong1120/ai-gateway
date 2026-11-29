//! Decrypt only the signed-in WebUI owner's OAuth session at the server-held authority.
use super::*;

fn cookie(h: &HeaderMap) -> Api<String> {
    let all: Vec<_> = h
        .get_all("cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|p| p.trim().split_once('='))
        .filter(|(name, _)| *name == "oauth_session_id")
        .map(|(_, v)| v)
        .collect();
    match all.as_slice() {
        [id] if !id.is_empty() && id.len() <= 255 && !id.chars().any(char::is_control) => {
            Ok(id.to_string())
        }
        _ => Err(problem(401, "請重新使用 Keycloak 登入後再管理使用者。")),
    }
}
pub(super) async fn userinfo(app: &App, token: &str, subject: &str) -> Api<Value> {
    let res = app
        .http
        .get(issuer_url(app, "/protocol/openid-connect/userinfo"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| offline())?;
    if matches!(res.status().as_u16(), 401 | 403) {
        return Err(expired());
    }
    let info = reply(res, 200, "暫時無法驗證 Keycloak Session。").await?;
    if info["sub"] != subject {
        return Err(expired());
    }
    Ok(info)
}
pub(super) async fn session(app: &App, owner: &User, id: &str) -> Api<String> {
    let mut tx = app.db.begin().await.map_err(|_| offline())?;
    let data:Option<(String,i64)>=sqlx::query_as("SELECT token,expires_at FROM oauth_session WHERE id=$1 AND user_id=$2 AND provider='oidc' FOR UPDATE").bind(id).bind(&owner.id).fetch_optional(&mut *tx).await.map_err(|_|offline())?;
    let (sealed, expiry) = data.ok_or_else(expired)?;
    let mut saved: Value =
        serde_json::from_slice(&app.config.cipher.decrypt(&sealed).map_err(|_| expired())?)
            .map_err(|_| expired())?;
    let mut access = saved["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(expired)?
        .to_owned();
    let subject = owner.subject.as_deref().ok_or_else(expired)?;
    if expiry <= now() + 300 {
        let refresh = saved["refresh_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(expired)?;
        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("client_id", &app.config.client),
        ];
        let mut req = app
            .http
            .post(issuer_url(app, "/protocol/openid-connect/token"));
        if !app.config.secret.is_empty() {
            if app.config.client_basic {
                req = req.basic_auth(&app.config.client, Some(&app.config.secret));
            } else {
                form.push(("client_secret", &app.config.secret));
            }
        }
        let res = req.form(&form).send().await.map_err(|_| offline())?;
        let status = res.status().as_u16();
        if status != 200 {
            if status == 401 {
                return Err(expired());
            }
            if status == 400 {
                let body = res.json::<Value>().await.unwrap_or(Value::Null);
                if body["error"] == "invalid_grant" {
                    return Err(expired());
                }
            }
            return Err(offline());
        }
        let fresh = reply(res, 200, "Keycloak Session 更新失敗。").await?;
        access = fresh["access_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(offline)?
            .to_owned();
        userinfo(app, &access, subject).await?;
        let ttl = fresh["expires_in"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or_else(offline)?;
        let at = now();
        let expiry = at.checked_add(ttl).ok_or_else(offline)?;
        for (field, v) in fresh.as_object().ok_or_else(offline)? {
            saved[field] = v.clone()
        }
        saved["expires_at"] = json!(expiry);
        let encrypted = app
            .config
            .cipher
            .encrypt(&serde_json::to_vec(&saved).map_err(|_| offline())?);
        sqlx::query("UPDATE oauth_session SET token=$2,expires_at=$3,updated_at=$4 WHERE id=$1")
            .bind(id)
            .bind(encrypted)
            .bind(expiry)
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(|_| offline())?;
    } else {
        userinfo(app, &access, subject).await?;
    }
    tx.commit().await.map_err(|_| offline())?;
    Ok(access)
}
pub(super) async fn access(app: &App, owner: &User, h: &HeaderMap) -> Api<String> {
    let id = cookie(h)?;
    let Some(redis) = &app.redis else {
        return session(app, owner, &id).await;
    };
    let mut conn = redis
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| offline())?;
    let key = format!("{}:oauth:refresh_lock:{id}", app.config.redis_prefix);
    let holder = Uuid::new_v4().to_string();
    let start = std::time::Instant::now();
    loop {
        let acquired: Option<String> = redis::cmd("SET")
            .arg(&key)
            .arg(&holder)
            .arg("NX")
            .arg("EX")
            .arg(60)
            .query_async(&mut conn)
            .await
            .map_err(|_| offline())?;
        if acquired.is_some() {
            break;
        }
        if start.elapsed() >= Duration::from_secs(8) {
            return Err(offline());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let result = session(app, owner, &id).await;
    let _: redis::RedisResult<i64> = redis::Script::new(
        "if redis.call('get',KEYS[1])==ARGV[1] then return redis.call('del',KEYS[1]) end return 0",
    )
    .key(&key)
    .arg(&holder)
    .invoke_async(&mut conn)
    .await;
    result
}
