use super::*;
use axum::http::HeaderMap;
use std::collections::HashSet;
use url::Url;

pub(super) struct Owner {
    pub id: String,
    pub subject: String,
    role: String,
}
const INVALID_TOKEN: Error = Error(401, "請使用有效的 Visionnaire 登入身分。");
const CONFIG: Error = Error(503, "尚未設定 Visionnaire 聊天的 Keycloak 身分驗證。");
const NO_ACCESS: Error = Error(403, "此帳號沒有公司工作助理的使用權限。");

async fn provider_config(app: &App, key: &str, fallback: &str) -> Api<String> {
    if !app.scope.persistent_oidc {
        return Ok(fallback.to_owned());
    }
    let saved: Option<Value> = sqlx::query_scalar("SELECT value FROM config WHERE key=$1")
        .bind(key)
        .fetch_optional(&app.host)
        .await
        .map_err(|_| DB)?;
    match saved {
        None => Ok(fallback.into()),
        Some(Value::String(v)) => Ok(v),
        Some(Value::Null) => Ok(String::new()),
        _ => Err(CONFIG),
    }
}
pub(super) async fn owner(app: &App, h: &HeaderMap) -> Api<Owner> {
    let mut headers = h.get_all("authorization").iter();
    let token = headers
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split_once(' '))
        .filter(|(k, t)| {
            k.eq_ignore_ascii_case("bearer")
                && !t.is_empty()
                && t.len() <= 16384
                && !t.chars().any(char::is_whitespace)
        })
        .map(|(_, t)| t)
        .ok_or(INVALID_TOKEN)?;
    if headers.next().is_some() {
        return Err(INVALID_TOKEN);
    }
    let discovery = provider_config(app, "oauth.provider_url", &app.scope.issuer).await?;
    let url = Url::parse(&discovery).map_err(|_| CONFIG)?;
    let issuer = discovery
        .strip_suffix("/.well-known/openid-configuration")
        .ok_or(CONFIG)?;
    if app.scope.audience.trim().is_empty()
        || url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(CONFIG);
    }
    let verifier = {
        let mut cached = app.verifier.lock().await;
        if cached.as_ref().is_none_or(|(url, _)| url != issuer) {
            let verifier = gateway_oidc::Verifier::new(
                issuer,
                &format!("{issuer}/protocol/openid-connect/certs"),
                &app.scope.audience,
                "RS256",
                Duration::from_secs(300),
                Duration::from_secs(5),
            )
            .map_err(|_| CONFIG)?;
            *cached = Some((issuer.to_owned(), Arc::new(verifier)));
        }
        cached.as_ref().unwrap().1.clone()
    };
    let claims = verifier.verify(token).await.map_err(|e| {
        if e == gateway_oidc::Error::Unavailable {
            Error(503, "暫時無法驗證 Visionnaire 身分。")
        } else {
            INVALID_TOKEN
        }
    })?;
    let subject = claims["sub"]
        .as_str()
        .filter(|s| s.trim() == *s && !s.is_empty() && s.chars().count() <= 255)
        .ok_or(INVALID_TOKEN)?;
    if claims["typ"] != "Bearer" {
        return Err(INVALID_TOKEN);
    }
    if !matches!(
        provider_config(app, "oauth.sub_claim", &app.scope.sub_claim)
            .await?
            .as_str(),
        "" | "sub"
    ) {
        return Err(Error(503, "公司工作助理的 OIDC 帳號連結須採用 sub。"));
    }
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT id,role FROM \"user\" WHERE oauth::jsonb #>> '{oidc,sub}'=$1 LIMIT 2",
    )
    .bind(subject)
    .fetch_all(&app.host)
    .await
    .map_err(|_| DB)?;
    match rows.as_slice() {
        [(id, role)] if matches!(role.as_str(), "admin" | "user") => Ok(Owner {
            id: id.clone(),
            role: role.clone(),
            subject: subject.to_owned(),
        }),
        _ => Err(Error(
            403,
            "請先使用相同的 Keycloak 帳號登入公司工作助理並確認帳號已啟用。",
        )),
    }
}
pub(super) async fn saved_user(app: &App, id: &str) -> Api<Owner> {
    let row:Option<(String,String)>=sqlx::query_as(r#"SELECT u.role,u.oauth::jsonb#>>'{oidc,sub}' FROM "user" u WHERE u.id=$1 AND u.role IN ('admin','user') AND jsonb_typeof(u.oauth::jsonb#>'{oidc,sub}')='string' AND NOT EXISTS(SELECT FROM "user" x WHERE x.id<>u.id AND x.oauth::jsonb#>>'{oidc,sub}'=u.oauth::jsonb#>>'{oidc,sub}')"#).bind(id).fetch_optional(&app.host).await.map_err(|_|DB)?;
    let (role, subject) = row
        .filter(|(_, s)| !s.is_empty() && s.trim() == s && s.chars().count() <= 255)
        .ok_or(NO_ACCESS)?;
    Ok(Owner {
        id: id.to_owned(),
        subject,
        role,
    })
}
pub(super) async fn billing_owner(app: &App, id: &str, provider: &str, daily: bool) -> Api<Owner> {
    let rows:Option<(String,String)>=sqlx::query_as(r#"
        SELECT u.role,u.oauth::jsonb->($2::text)->>'sub' FROM "user" u
          WHERE u.id=$1 AND u.role IN ('admin','user')
            AND jsonb_typeof(u.oauth::jsonb->($2::text)->'sub')='string'
            AND NOT EXISTS(SELECT FROM "user" x WHERE x.id<>u.id AND jsonb_typeof(x.oauth::jsonb->($2::text)->'sub')='string' AND
               CASE WHEN $3 THEN btrim(x.oauth::jsonb->($2::text)->>'sub',$4)=btrim(u.oauth::jsonb->($2::text)->>'sub',$4)
                    ELSE x.oauth::jsonb->($2::text)->>'sub'=u.oauth::jsonb->($2::text)->>'sub' END)
    "#).bind(id).bind(provider).bind(daily).bind(" \t\r\n\u{b}\u{c}\u{1c}\u{1d}\u{1e}\u{1f}\u{85}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}").fetch_optional(&app.host).await.map_err(|_|DB)?;
    let (role, subject) = rows
        .filter(|(_, s)| !s.trim().is_empty())
        .ok_or(NO_ACCESS)?;
    Ok(Owner {
        id: id.into(),
        subject,
        role,
    })
}
pub(super) async fn writer(app: &App, h: &HeaderMap) -> Api<Owner> {
    let owner = owner(app, h).await?;
    granted(app, owner).await
}
pub(super) async fn granted(app: &App, owner: Owner) -> Api<Owner> {
    granted_model(app, owner, MODEL).await
}
/// The private provider only calls this for explicitly configured ordinary LiteLLM models.
pub(super) async fn granted_billed_model(app: &App, owner: Owner, model: &str) -> Api<Owner> {
    // Stock WebUI allows administrators to use provider models with no workspace row.
    // Existing rows (including disabled overrides) keep all the workspace restrictions.
    if owner.role == "admin"
        && (app.scope.admin_bypass || app.scope.bypass)
        && sqlx::query_scalar::<_, bool>("SELECT NOT EXISTS(SELECT FROM model WHERE id=$1)")
            .bind(model)
            .fetch_one(&app.host)
            .await
            .map_err(|_| DB)?
    {
        return Ok(owner);
    }
    granted_model(app, owner, model).await
}
pub(super) async fn granted_model(app: &App, owner: Owner, model: &str) -> Api<Owner> {
    let active: bool = if app.scope.native_models {
        // A stock WebUI OpenAI connection uses model grants without executing a stored Function.
        webui_identity::administrator_owns_model(&app.host, model)
            .await
            .map_err(|_| DB)?
    } else {
        app.scope.functions && sqlx::query_scalar("SELECT EXISTS(SELECT FROM function f JOIN model m ON m.id=f.id WHERE f.id=$1 AND f.type='pipe' AND f.is_active AND m.is_active)")
            .bind(model).fetch_one(&app.host).await.map_err(|_| DB)?
    };
    if !active {
        return Err(Error(503, "公司工作助理尚未啟用。"));
    }
    if app.scope.bypass || (owner.role == "admin" && app.scope.admin_bypass) {
        return Ok(owner);
    }
    let mut seen = HashSet::new();
    let mut next = model.to_owned();
    while !next.is_empty() {
        if !seen.insert(next.clone()) || seen.len() > 64 {
            return Err(NO_ACCESS);
        }
        let row: Option<(bool, Option<String>)> = sqlx::query_as(webui_identity::MODEL_READ)
            .bind(&owner.id)
            .bind(&next)
            .bind(app.scope.native_models)
            .fetch_optional(&app.host)
            .await
            .map_err(|_| DB)?;
        match row {
            Some((true, base)) => next = base.unwrap_or_default(),
            None if next != model && owner.role == "admin" && !app.scope.native_models => break,
            _ => return Err(NO_ACCESS),
        }
    }
    Ok(owner)
}
