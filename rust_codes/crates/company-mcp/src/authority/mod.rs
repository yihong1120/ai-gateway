//! Private same-host authority. Recipient-bound access is checked again before any result leaves the service.
mod browser;
mod eip;
mod nas;
mod operations;
#[cfg(test)]
use company_agent::bound_reads::pdf;
mod store;
use super::{
    backend::{Backend, Failure},
    service::Catalog,
    Settings,
};
use anyhow::{ensure, Context, Result};
use axum::{
    body::{to_bytes, Body},
    extract::{ConnectInfo, Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use gateway_oidc::Verifier;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool,
};
use std::{
    env,
    net::SocketAddr,
    str::FromStr,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Debug)]
pub(super) enum Error {
    Authentication,
    Unavailable,
    Denied(&'static str, &'static str),
    Domain(String, String),
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}
impl From<Failure> for Error {
    fn from(f: Failure) -> Self {
        match f {
            Failure::Authentication => Self::Authentication,
            Failure::Unavailable => Self::Unavailable,
            Failure::Denied { code, message } => Self::Domain(code, message),
        }
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (s, v) = match self {
            Self::Unavailable => (503, json!({"code":"authorization_unavailable"})),
            Self::Authentication => (401, json!({"code":"authentication_required"})),
            Self::Denied(code, message) => (409, json!({ "code":code,"message":message})),
            Self::Domain(code, message) => (409, json!({"code":code,"message":message})),
        };
        (StatusCode::from_u16(s).unwrap(), Json(v)).into_response()
    }
}
#[derive(Serialize, PartialEq, Eq)]
struct Access {
    owner: String,
    subject: String,
    client: String,
    expires: u64,
    issuer: String,
    resource: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    protocol: u8,
    action: Action,
    tool: Option<String>,
    #[serde(default)]
    arguments: Map<String, Value>,
    output: Option<Map<String, Value>>,
}
#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Action {
    Health,
    Authorize,
    Grant,
    Audit,
    Execute,
    Validate,
}

struct Authority {
    cfg: Settings,
    key: Vec<u8>,
    db: PgPool,
    eip: PgPool,
    netask: company_netask::AccountStore,
    webui: PgPool,
    schema: String,
    verifier: Verifier,
    http: reqwest::Client,
    eip_ack: bool,
    nas: nas::Settings,
    webui_origin: reqwest::Url,
    max_pending: i64,
    max_pending_per_user: i64,
    client_id: String,
    client_secret: String,
    adapter: Option<Backend>,
    catalog: Catalog,
}

impl Authority {
    async fn identity(&self, token: &str) -> Result<Access, Error> {
        if token.is_empty() || token.len() > 16384 || token.chars().any(char::is_whitespace) {
            return Err(Error::Authentication);
        }
        let c = self.verifier.verify(token).await.map_err(|e| {
            if e == gateway_oidc::Error::Unavailable {
                Error::Unavailable
            } else {
                Error::Authentication
            }
        })?;
        let subject = c["sub"]
            .as_str()
            .filter(|v| !v.is_empty() && v.trim() == *v && v.chars().count() <= 255)
            .ok_or(Error::Authentication)?;
        let party = c["azp"]
            .as_str()
            .filter(|p| self.cfg.clients.iter().any(|c| c == *p))
            .ok_or(Error::Authentication)?;
        let issued = c["iat"].as_u64().ok_or(Error::Authentication)?;
        let expires = c["exp"].as_u64().ok_or(Error::Authentication)?;
        if !c["scope"]
            .as_str()
            .unwrap_or("")
            .split_whitespace()
            .any(|s| s == "company.resources")
            || c.get("typ").is_some_and(|v| !v.is_null() && v != "Bearer")
            || issued > now()
            || expires <= now()
            || !(1..=300).contains(&expires.saturating_sub(issued))
        {
            return Err(Error::Authentication);
        }
        let mut reply = self
            .http
            .post(format!(
                "{}/protocol/openid-connect/token/introspect",
                self.cfg.issuer
            ))
            .basic_auth(&self.client_id, Some(&self.client_secret))
            .form(&[("token", token), ("token_type_hint", "access_token")])
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        if reply.status() != 200 {
            return Err(Error::Unavailable);
        }
        let mut bytes = vec![];
        while let Some(chunk) = reply.chunk().await.map_err(|_| Error::Unavailable)? {
            if bytes.len() + chunk.len() > 65536 {
                return Err(Error::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        let current: Value = serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
        if !current.is_object() {
            return Err(Error::Unavailable);
        }
        if current["active"] != true
            || current["sub"] != subject
            || current
                .get("client_id")
                .or(current.get("azp"))
                .and_then(Value::as_str)
                != Some(party)
        {
            return Err(Error::Authentication);
        }
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT id,role FROM \"user\" WHERE oauth::jsonb#>>'{oidc,sub}'=$1 LIMIT 2",
        )
        .bind(subject)
        .fetch_all(&self.webui)
        .await?;
        let [(owner, role)] = rows.as_slice() else {
            return Err(Error::Authentication);
        };
        if !matches!(role.as_str(), "user" | "admin")
            || owner.is_empty()
            || owner.chars().count() > 255
            || expires <= now()
        {
            return Err(Error::Authentication);
        }
        Ok(Access {
            owner: owner.clone(),
            subject: subject.into(),
            client: party.into(),
            expires,
            issuer: self.cfg.issuer.clone(),
            resource: self.cfg.resource.clone(),
        })
    }

    async fn verify_grant(&self, access: &Access) -> Result<(), Error> {
        let mut tx = self.db.begin().await?;
        store::grant(&mut tx, access).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn execute(&self, access: &Access, name: &str, args: &Value) -> Result<Value, Error> {
        match name {
            "eip_query"
            | "eip_attachments"
            | "eip_calendar_query"
            | "eip_calendar_detail"
            | "eip_document_read"
            | "eip_read_attachment" => {
                store::rate(&self.db, &access.owner).await?;
                eip::execute(self, access, name, args).await
            }
            "calendar_plan_prepare" => {
                store::rate(&self.db, &access.owner).await?;
                eip::execute(self, access, "eip_calendar_prepare", args).await
            }
            "connections_list" => {
                store::rate(&self.db, &access.owner).await?;
                nas::connections(self, access).await
            }
            "nas_roots" | "nas_list" | "nas_search" | "nas_read" => {
                store::rate(&self.db, &access.owner).await?;
                nas::execute(self, access, name, args).await
            }
            "operation_status" => {
                store::rate(&self.db, &access.owner).await?;
                operations::status(self, access, args["operation"].as_str().ok_or(invalid())?).await
            }
            "document_analysis_prepare" => {
                store::rate(&self.db, &access.owner).await?;
                operations::prepare(self, access, args).await
            }
            "artifact_get" => {
                store::rate(&self.db, &access.owner).await?;
                store::artifact(
                    &self.db,
                    &self.cfg.origin,
                    access,
                    args["workspace"].as_str().ok_or(Error::Unavailable)?,
                    args["artifact"].as_str().ok_or(Error::Unavailable)?,
                )
                .await
            }
            "workspace_prepare" => {
                store::rate(&self.db, &access.owner).await?;
                store::prepare(
                    &self.db,
                    &self.eip,
                    &self.schema,
                    access,
                    args["request_id"].as_str().ok_or(Error::Unavailable)?,
                )
                .await
            }
            _ => Err(Error::Denied("unknown_tool", "公司 MCP 不提供此工具。")),
        }
    }

    async fn validate(
        &self,
        access: &Access,
        name: &str,
        args: &Value,
        output: Option<&Value>,
    ) -> Result<(), Error> {
        match name {
            "workspace_prepare" | "connections_list" => Ok(()),
            "nas_roots" | "nas_list" | "nas_search" | "nas_read" => {
                nas::validate(self, access, name, args, output).await
            }
            "operation_status" => {
                operations::status(self, access, args["operation"].as_str().ok_or(invalid())?)
                    .await?;
                Ok(())
            }
            "document_analysis_prepare"
            | "calendar_plan_prepare"
            | "eip_query"
            | "eip_attachments"
            | "eip_calendar_query"
            | "eip_calendar_detail"
            | "eip_document_read"
            | "eip_read_attachment" => {
                let mut tx = self.db.begin().await?;
                operations::context(
                    &self.eip,
                    self.eip_ack,
                    &mut tx,
                    access,
                    args["workspace"].as_str().ok_or(invalid())?,
                )
                .await?;
                tx.commit().await?;
                Ok(())
            }
            "artifact_get" => {
                let mut tx = self.db.begin().await?;
                store::workspace(
                    &mut tx,
                    access,
                    args["workspace"].as_str().ok_or(Error::Unavailable)?,
                )
                .await?;
                tx.commit().await?;
                Ok(())
            }
            _ => Err(Error::Denied("unknown_tool", "公司 MCP 不提供此工具。")),
        }
    }

    async fn analysis_ready(&self, db: &mut sqlx::PgConnection) -> Result<bool, Error> {
        // The executor holds the marker for its mode and this authority’s configuration.
        let contract = company_agent::runtime::mcp_contract(
            &self.cfg.resource,
            &self.cfg.issuer,
            &self.cfg.clients,
            &self.catalog.digest,
        );
        let key =
            company_agent::runtime::mcp_worker_key(&self.schema, &contract, self.adapter.is_none());
        let ready = company_agent::runtime::worker_ready(db, key)
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok(ready)
    }

    async fn dispatch(&self, c: Command, token: &str) -> Result<Value, Error> {
        if c.protocol != 1 || c.tool.as_ref().is_some_and(|v| v.chars().count() > 100) {
            return Err(invalid());
        }
        if c.action == Action::Health {
            let canonical = json!({"protocol":1,"resource":self.cfg.resource,"issuer":self.cfg.issuer,"clients":self.cfg.clients,"tools":self.catalog.digest});
            // Check the paid executor when this deployment permits EIP. A
            // compatibility adapter must also prove it serves our tool contract.
            if (self.eip_ack || self.adapter.is_some())
                && !self.analysis_ready(&mut *self.db.acquire().await?).await?
            {
                let meta = self
                    .adapter
                    .as_ref()
                    .ok_or(Error::Unavailable)?
                    .request("health", None, None, &json!({}), None)
                    .await?;
                if meta != canonical {
                    return Err(Error::Unavailable);
                }
            }
            sqlx::query("SELECT 1 FROM mcp_grants LIMIT 1")
                .execute(&self.db)
                .await?;
            return Ok(canonical);
        }
        let access = self.identity(token).await?;
        if c.action == Action::Authorize {
            return Ok(json!(access));
        }
        self.verify_grant(&access).await?;
        if c.action == Action::Grant {
            return Ok(json!({"authorized":true}));
        }
        let name = c.tool.as_deref().unwrap_or("");
        let validator = self
            .catalog
            .validators
            .get(name)
            .ok_or(Error::Denied("unknown_tool", "公司 MCP 不提供此工具。"))?;
        if c.action == Action::Audit {
            sqlx::query("INSERT INTO audit(job,owner,action,status,created) VALUES(NULL,$1,$2,'done',extract(epoch from now()))")
                .bind(&access.owner).bind(format!("mcp:{name}")).execute(&self.db).await?;
            return Ok(json!({"recorded":true}));
        }
        let args = Value::Object(c.arguments);
        if !validator.is_valid(&args) {
            return Err(invalid());
        }
        if c.action == Action::Validate {
            let output = c.output.map(Value::Object);
            self.validate(&access, name, &args, output.as_ref()).await?;
            return Ok(json!({"valid":true}));
        }
        let output =
            tokio::time::timeout(Duration::from_secs(120), self.execute(&access, name, &args))
                .await
                .map_err(|_| Error::Unavailable)??;
        if self.identity(token).await? != access {
            return Err(Error::Authentication);
        }
        self.verify_grant(&access).await?;
        self.validate(&access, name, &args, Some(&output)).await?;
        if output.to_string().len() > 128 * 1024 {
            return Err(Error::Denied(
                "result_too_large",
                "結果超過上限，請縮小查詢或使用分頁。",
            ));
        }
        Ok(output)
    }
}

fn invalid() -> Error {
    Error::Denied("invalid_arguments", "工具參數格式或範圍不符。")
}

async fn handle(
    State(s): State<Arc<Authority>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request<Body>,
) -> Response {
    if peer.ip() != std::net::Ipv4Addr::LOCALHOST
        || req.uri().query().is_some()
        || req.headers().contains_key("origin")
        || req.headers().contains_key("cookie")
        || req.headers().get_all("authorization").iter().count() != 1
        || !req
            .headers()
            .get("authorization")
            .is_some_and(|v| v.as_bytes().len() <= 512 && v.as_bytes().ct_eq(&s.key).into())
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"code":"backend_access_denied"})),
        )
            .into_response();
    }
    if req
        .headers()
        .get_all("x-company-mcp-assertion")
        .iter()
        .count()
        > 1
    {
        return Error::Authentication.into_response();
    }
    let token = req
        .headers()
        .get("x-company-mcp-assertion")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let Ok(bytes) = to_bytes(req.into_body(), 256 * 1024).await else {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({"code":"request_too_large"})),
        )
            .into_response();
    };
    let Ok(cmd) = serde_json::from_slice(&bytes) else {
        return invalid().into_response();
    };
    match s.dispatch(cmd, &token).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn pool(dsn: &str, schema: &str) -> Result<PgPool> {
    let options = PgConnectOptions::from_str(dsn)
        .map_err(|_| anyhow::anyhow!("invalid PostgreSQL settings"))?
        .options([("search_path", schema), ("statement_timeout", "30000")]);
    Ok(PgPoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await?)
}
fn schema(name: &str, base: &str) -> Result<String> {
    let value = env::var(name).unwrap_or_else(|_| base.into());
    ensure!(
        value.len() <= 63
            && (value == base
                || value
                    .strip_prefix(&format!("{base}_"))
                    .is_some_and(|tail| !tail.is_empty()
                        && tail
                            .bytes()
                            .all(|c| c == b'_' || c.is_ascii_lowercase() || c.is_ascii_digit()))),
        "invalid schema {name}"
    );
    Ok(value)
}
fn nonempty(name: &str) -> Result<String> {
    let value = env::var(name).with_context(|| format!("set {name}"))?;
    ensure!(!value.trim().is_empty(), "set {name}");
    Ok(value)
}

pub async fn serve() -> Result<()> {
    let cfg = Settings::load()?;
    let adapter = if env::var("RUST_MCP_REQUIRE_NATIVE_WORKER").as_deref() == Ok("true") {
        None
    } else {
        Some(crate::config::backend_from_env(
            "COMPANY_MCP_RESOURCE_ADAPTER_URL",
        )?)
    };
    let host_issuer = nonempty("OPENID_PROVIDER_URL")?;
    ensure!(
        host_issuer
            .split("/.well-known/")
            .next()
            .unwrap_or("")
            .trim_end_matches('/')
            == cfg.issuer,
        "WebUI and MCP issuer must match"
    );
    let client_id = nonempty("COMPANY_MCP_INTROSPECTION_CLIENT")?;
    let client_secret = nonempty("COMPANY_MCP_INTROSPECTION_SECRET")?;
    let verifier = Verifier::new(
        &cfg.issuer,
        &format!("{}/protocol/openid-connect/certs", cfg.issuer),
        &cfg.resource,
        "RS256",
        Duration::from_secs(300),
        Duration::from_secs(5),
    )
    .map_err(|_| anyhow::anyhow!("invalid verification settings"))?;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(5))
        .build()?;
    let agent_schema = schema("COMPANY_AGENT_DB_SCHEMA", "company_agent")?;
    let db = pool(&nonempty("COMPANY_AGENT_DATABASE_URL")?, &agent_schema).await?;
    let webui_dsn = nonempty("DATABASE_URL")?;
    let webui = pool(&webui_dsn, "public").await?;
    let eip = pool(
        &env::var("EIP_DATABASE_URL").unwrap_or(webui_dsn),
        &schema("EIP_DB_SCHEMA", "eip")?,
    )
    .await?;
    let key = format!("Bearer {}", crate::config::backend_key()?).into_bytes();
    let port = env::var("COMPANY_MCP_AUTHORITY_PORT")
        .unwrap_or_else(|_| "18092".into())
        .parse::<u16>()?;
    ensure!(
        port >= 1024 && adapter.as_ref().and_then(|backend| backend.port()) != Some(port),
        "authority and domain adapter require distinct loopback ports"
    );
    let webui_origin = reqwest::Url::parse(
        &env::var("COMPANY_AGENT_WEBUI_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into()),
    )?;
    ensure!(
        webui_origin.username().is_empty()
            && webui_origin.password().is_none()
            && webui_origin.path() == "/"
            && webui_origin.query().is_none()
            && webui_origin.fragment().is_none()
            && (webui_origin.scheme() == "https"
                || (webui_origin.scheme() == "http"
                    && matches!(
                        webui_origin.host_str(),
                        Some("127.0.0.1" | "localhost" | "[::1]")
                    ))),
        "invalid WebUI origin"
    );
    let policy: Value = match env::var_os("COMPANY_AGENT_CONFIG") {
        Some(p) => serde_json::from_reader(std::fs::File::open(p)?)?,
        None => json!({}),
    };
    let limit = |key: &str, default: i64, max: i64| -> Result<i64> {
        let value = match policy.get(key) {
            Some(v) => v.as_i64().context("invalid capacity setting")?,
            None => default,
        };
        ensure!((1..=max).contains(&value), "invalid {key}");
        Ok(value)
    };
    let state = Arc::new(Authority {
        webui_origin,
        max_pending: limit("max_pending_jobs", 500, 10000)?,
        max_pending_per_user: limit("max_pending_per_user", 20, 1000)?,
        nas: nas::Settings::load()?,
        netask: company_netask::AccountStore::using_pool(
            eip.clone(),
            company_netask::AccountStore::key_path()?,
        ),
        eip_ack: matches!(
            env::var("COMPANY_MCP_EIP_TRANSPORT_ACKNOWLEDGED")
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str(),
            "true" | "1"
        ),
        cfg,
        key,
        db,
        webui,
        eip,
        schema: agent_schema,
        verifier,
        http,
        client_id,
        client_secret,
        adapter,
        catalog: Catalog::load()?,
    });
    let app = Router::new()
        .route("/internal/company-mcp", post(handle))
        .merge(browser::routes())
        .layer(axum::middleware::from_fn(
            |req: Request, next: axum::middleware::Next| async move {
                let mut res = next.run(req).await;
                for (k, v) in [
                    ("cache-control", "no-store"),
                    ("x-content-type-options", "nosniff"),
                    ("referrer-policy", "no-referrer"),
                ] {
                    res.headers_mut().insert(k, HeaderValue::from_static(v));
                }
                res
            },
        ))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod nas_contract;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod eip_contract;
