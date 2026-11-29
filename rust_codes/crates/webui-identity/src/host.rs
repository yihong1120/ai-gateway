//! Company-owned browser account synchronization with Open WebUI and Visionnaire.
#[path = "oauth.rs"]
mod oauth;
#[path = "users.rs"]
mod users;
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{delete, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{
    env,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;
use uuid::Uuid;

#[derive(Clone)]
struct App {
    db: PgPool,
    redis: Option<redis::Client>,
    config: Arc<Config>,
    http: Client,
}
struct Config {
    host: Url,
    canonical: Url,
    issuer: Url,
    origin: String,
    client: String,
    secret: String,
    cipher: fernet::Fernet,
    redis_prefix: String,
    client_basic: bool,
}
#[derive(Debug)]
struct Error(u16, Value);
type Api<T> = Result<T, Error>;
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (
            StatusCode::from_u16(self.0).unwrap_or(StatusCode::BAD_GATEWAY),
            Json(json!({"detail":self.1})),
        )
            .into_response()
    }
}
fn problem(status: u16, msg: &str) -> Error {
    Error(status, json!(msg))
}
fn offline() -> Error {
    problem(503, "身分管理服務暫時無法使用。")
}
fn expired() -> Error {
    problem(401, "Keycloak Session 已失效，請重新登入。")
}
fn forbidden() -> Error {
    problem(403, "只有管理員可以管理使用者。")
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn opt(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}
fn trusted(value: &str, loopback: bool) -> Result<Url> {
    let u = Url::parse(value)?;
    ensure!(
        u.host().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none(),
        "invalid identity service address"
    );
    if loopback {
        ensure!(
            u.scheme() == "http"
                && matches!(u.host_str(), Some("127.0.0.1" | "[::1]"))
                && u.path() == "/",
            "expected loopback HTTP origin"
        )
    } else {
        ensure!(u.scheme() == "https", "expected HTTPS issuer")
    }
    Ok(u)
}
impl App {
    fn load() -> Result<Self> {
        let host = trusted(
            &opt("COMPANY_AGENT_WEBUI_URL", "http://127.0.0.1:8080"),
            true,
        )?;
        let canonical = trusted(
            &opt("RUST_VISIONNAIRE_IDENTITY_BASE", "http://127.0.0.1:8005"),
            true,
        )?;
        let discovery = env::var("OPENID_PROVIDER_URL").context("set OPENID_PROVIDER_URL")?;
        let issuer = trusted(
            discovery
                .strip_suffix("/.well-known/openid-configuration")
                .context("expected OIDC discovery URL")?,
            false,
        )?;
        ensure!(
            issuer.path().contains("/realms/"),
            "expected Keycloak realm issuer"
        );
        let secret = env::var("OAUTH_SESSION_TOKEN_ENCRYPTION_KEY")
            .or_else(|_| env::var("WEBUI_SECRET_KEY"))
            .context("set WebUI's OAuth session encryption key")?;
        ensure!(!secret.is_empty(), "empty OAuth encryption key");
        let key = if secret.len() == 44 {
            secret
        } else {
            URL_SAFE.encode(Sha256::digest(secret.as_bytes()))
        };
        let cipher = fernet::Fernet::new(&key).context("invalid OAuth session encryption key")?;
        let db = PgPoolOptions::new()
            .max_connections(8)
            .acquire_timeout(Duration::from_secs(5))
            .connect_lazy(&env::var("DATABASE_URL").context("set WebUI DATABASE_URL")?)?;
        let redis = env::var("REDIS_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .map(redis::Client::open)
            .transpose()
            .map_err(|_| anyhow::anyhow!("invalid Redis URL"))?;
        let origin = opt("WEBUI_URL", &opt("EIP_WEBUI_ORIGIN", ""))
            .trim_end_matches('/')
            .to_owned();
        if !origin.is_empty() {
            let u = Url::parse(&origin)?;
            ensure!(
                u.origin().ascii_serialization() == origin,
                "set WEBUI_URL to the WebUI origin"
            )
        }
        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self {
            db,
            redis,
            http,
            config: Arc::new(Config {
                host,
                canonical,
                issuer,
                origin,
                client: env::var("OAUTH_CLIENT_ID")?,
                secret: opt("OAUTH_CLIENT_SECRET", ""),
                cipher,
                redis_prefix: opt("REDIS_KEY_PREFIX", "open-webui"),
                client_basic: opt("OAUTH_TOKEN_ENDPOINT_AUTH_METHOD", "client_secret_post")
                    == "client_secret_basic",
            }),
        })
    }
    fn host_request(
        &self,
        h: &HeaderMap,
        method: Method,
        path: &str,
    ) -> Api<reqwest::RequestBuilder> {
        if !h.contains_key("cookie") && !h.contains_key("authorization") {
            return Err(problem(401, "請先登入。"));
        }
        let mut req = self
            .http
            .request(method, self.config.host.join(path).map_err(|_| offline())?);
        for key in ["cookie", "authorization"] {
            if h.get_all(key).iter().count() > 1 {
                return Err(problem(401, "請先登入。"));
            }
            if let Some(v) = h.get(key) {
                req = req.header(key, v);
            }
        }
        Ok(req)
    }
    async fn owner(&self, h: &HeaderMap, admin: bool) -> Api<User> {
        let resp = self
            .host_request(h, Method::GET, "/api/v1/auths/")?
            .send()
            .await
            .map_err(|_| offline())?;
        let user = reply(resp, 200, "Open WebUI 帳號驗證失敗。").await?;
        let id = user["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(offline)?;
        let current = users::target(self, id).await?;
        let role = current["role"].as_str().ok_or_else(offline)?;
        if !matches!(role, "admin" | "user") || user["role"] != role {
            return Err(problem(403, "帳號尚未啟用。"));
        }
        if admin && role != "admin" {
            return Err(forbidden());
        }
        Ok(User {
            id: id.into(),
            role: role.into(),
            subject: current["oauth"]["oidc"]["sub"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        })
    }
    async fn canonical(
        &self,
        method: Method,
        path: &[&str],
        access: &str,
        body: Option<&Value>,
        expected: u16,
    ) -> Api<Value> {
        let mut url = self.config.canonical.clone();
        if path
            .iter()
            .any(|p| p.is_empty() || matches!(*p, "." | ".."))
        {
            return Err(offline());
        }
        url.path_segments_mut()
            .map_err(|_| offline())?
            .clear()
            .extend(["internal", "openwebui", "users"])
            .extend(path.iter().copied());
        let mut req = self.http.request(method, url).bearer_auth(access);
        if let Some(body) = body {
            req = req.json(body)
        }
        reply(
            req.send().await.map_err(|_| offline())?,
            expected,
            "Visionnaire 使用者同步失敗。",
        )
        .await
    }
}
struct User {
    id: String,
    role: String,
    subject: Option<String>,
}
async fn reply(mut response: reqwest::Response, expected: u16, fallback: &str) -> Api<Value> {
    let status = response.status().as_u16();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| offline())? {
        if body.len() + chunk.len() > 1024 * 1024 {
            return Err(offline());
        }
        body.extend_from_slice(&chunk)
    }
    let value = serde_json::from_slice::<Value>(&body).ok();
    if status != expected {
        let code = if (400..=599).contains(&status) {
            status
        } else {
            502
        };
        return Err(Error(
            code,
            value
                .and_then(|v| v.get("detail").cloned())
                .unwrap_or(json!(fallback)),
        ));
    }
    value.ok_or_else(offline)
}
fn issuer_url(app: &App, tail: &str) -> String {
    format!("{}{tail}", app.config.issuer.as_str().trim_end_matches('/'))
}
fn ui_base(app: &App) -> &str {
    app.config
        .issuer
        .as_str()
        .split_once("/realms/")
        .map(|(s, _)| s)
        .unwrap_or("")
}
async fn identity(State(app): State<App>, h: HeaderMap) -> Api<Json<Value>> {
    let a = app.owner(&h, false).await?;
    let admin = a.role == "admin";
    Ok(Json(
        json!({"provider":"Visionnaire Keycloak","admin":admin,"source_of_truth":"visionnaire","conflict_policy":"reject_email_without_matching_oidc_sub","account_url":format!("{}/realms/visionnaire/account/#/security/signingin",ui_base(&app)),"visionnaire_users_url":if admin{Some("/connections/users")}else{None},"openwebui_users_url":if admin{Some("/admin/users")}else{None}}),
    ))
}
async fn list(State(app): State<App>, h: HeaderMap) -> Api<Redirect> {
    app.owner(&h, true).await?;
    Ok(Redirect::to(&format!(
        "{}/users",
        ui_base(&app).trim_end_matches("/keycloak")
    )))
}
async fn headers(State(app): State<App>, req: Request, next: Next) -> Response {
    // Browser forms cannot send JSON cross-site. Also reject any explicit foreign Origin on a mutation.
    let origin = req.headers().get("origin").and_then(|v| v.to_str().ok());
    let mut res = if !matches!(*req.method(), Method::GET | Method::HEAD)
        && (req.headers().get_all("origin").iter().count() > 1
            || origin.is_some_and(|s| app.config.origin.is_empty() || s != app.config.origin))
    {
        problem(403, "請從本站操作。").into_response()
    } else {
        next.run(req).await
    };
    for (k, v) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
    ] {
        res.headers_mut().insert(k, HeaderValue::from_static(v));
    }
    res
}
fn router(app: App) -> Router {
    Router::new()
        .route("/connections/identity", get(identity))
        .route("/connections/users", get(list))
        .route("/api/v1/auths/update/password", post(users::password))
        .route("/api/v1/auths/add", post(users::create))
        .route("/api/v1/users/{id}/update", post(users::update))
        .route("/api/v1/users/{id}", delete(users::remove))
        .layer(DefaultBodyLimit::max(512 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), headers))
        .with_state(app)
}
pub async fn serve() -> Result<()> {
    let bind: SocketAddr = opt("RUST_WEBUI_IDENTITY_LISTEN", "127.0.0.1:18083").parse()?;
    ensure!(
        bind.ip().is_loopback(),
        "identity listener requires loopback"
    );
    let app = App::load()?;
    let socket = tokio::net::TcpListener::bind(bind).await?;
    axum::serve(socket, router(app))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

/// Server-side OAuth access for configured, read-only company Agent connections.
/// The host owns token rotation. Only the most recent OIDC login may be used.
pub struct BackgroundSessions(App);
impl BackgroundSessions {
    pub fn load() -> Result<Self> {
        Ok(Self(App::load()?))
    }
    pub async fn current(&self, owner: &str, subject: &str) -> Result<String> {
        let q = r#"SELECT s.id FROM oauth_session s JOIN "user" u ON u.id=s.user_id WHERE s.user_id=$1 AND s.provider='oidc' AND u.role IN ('user','admin') AND u.oauth::jsonb#>>'{oidc,sub}'=$2 ORDER BY s.created_at DESC,s.id DESC LIMIT 1"#;
        let id: String = sqlx::query_scalar(q)
            .bind(owner)
            .bind(subject)
            .fetch_one(&self.0.db)
            .await
            .context("missing current OIDC login")?;
        let user = User {
            id: owner.into(),
            role: String::new(),
            subject: Some(subject.into()),
        };
        let token = oauth::session(&self.0, &user, &id)
            .await
            .map_err(|_| anyhow::anyhow!("owner login requires renewal"))?;
        let current: Option<String> = sqlx::query_scalar(q)
            .bind(owner)
            .bind(subject)
            .fetch_optional(&self.0.db)
            .await?;
        ensure!(
            current.as_deref() == Some(&id),
            "current OIDC login changed"
        );
        Ok(token)
    }
}
