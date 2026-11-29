use std::{env, net::SocketAddr, path::Path, str::FromStr};

use ipnet::IpNet;
use reqwest::Url;
use serde_json::Value;
use sqlx::postgres::PgConnectOptions;

pub(super) struct Config {
    pub listen: SocketAddr,
    pub dsn: PgConnectOptions,
    pub schema: String,
    pub upstream: Url,
    pub master_key: String,
    pub environment: String,
    pub models: Vec<String>,
    pub codex: Option<(String, Value)>,
    pub mcp: Value,
    pub origin: String,
    pub allow: Vec<IpNet>,
    pub deny: Vec<IpNet>,
    pub bridge: Option<String>,
    pub proxy: Option<String>,
    pub issuer: Url,
    pub directory_client: String,
    pub directory_secret: String,
    pub role_client: String,
    pub roles: Vec<String>,
    pub admin_roles: Vec<String>,
    pub audience: Option<String>,
    pub control_origins: Vec<String>,
    pub approval_path: String,
}

fn csv(name: &str) -> Vec<String> {
    env::var(name)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from)
        .collect()
}
fn required(name: &str) -> Result<String, String> {
    env::var(name)
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing {name}"))
}
fn endpoint(value: &str, scheme: &str) -> Result<Url, &'static str> {
    let url = Url::parse(value).map_err(|_| "invalid service URL")?;
    if url.scheme() != scheme
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("invalid service URL");
    }
    Ok(url)
}
pub(super) fn schema_valid(value: &str) -> bool {
    value == "company_ai_access"
        || (value.len() <= 63
            && value
                .strip_prefix("company_ai_access_")
                .is_some_and(|suffix| {
                    !suffix.is_empty()
                        && suffix
                            .bytes()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                }))
}
fn bounded_id(value: &str, max: usize, allow_slash: bool) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c) || (allow_slash && c == b'/'))
}
pub(super) fn local_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}
fn networks(name: &str) -> Result<Vec<IpNet>, String> {
    csv(name)
        .iter()
        .map(|s| {
            let net: IpNet = s.parse().map_err(|_| format!("invalid {name}"))?;
            (net.addr() == net.network())
                .then_some(net)
                .ok_or_else(|| format!("invalid {name}"))
        })
        .collect()
}

pub(super) fn registry_options() -> Result<(PgConnectOptions, String), Box<dyn std::error::Error>> {
    let dsn_text = required("AI_ACCESS_DATABASE_URL")?;
    let dsn = PgConnectOptions::from_str(&dsn_text).map_err(|_| "invalid PostgreSQL URL")?;
    if !local_host(dsn.get_host()) && dsn.get_socket().is_none() {
        return Err("AI access PostgreSQL must use loopback or a Unix socket".into());
    }
    let schema = env::var("AI_ACCESS_DB_SCHEMA").unwrap_or_else(|_| "company_ai_access".into());
    if !schema_valid(&schema) {
        return Err("invalid company AI registry schema".into());
    }
    Ok((dsn, schema))
}
impl Config {
    pub fn load() -> Result<Self, Box<dyn std::error::Error>> {
        let listen: SocketAddr = env::var("RUST_MODEL_GATEWAY_LISTEN")
            .unwrap_or_else(|_| "127.0.0.1:18013".into())
            .parse()?;
        let (dsn, schema) = registry_options()?;
        let origin = endpoint(&required("AI_ACCESS_ORIGIN")?, "https")?;
        let upstream = endpoint(&required("AI_ACCESS_LITELLM_URL")?, "http")?;
        if origin.path() != "/"
            || upstream.path() != "/"
            || !local_host(upstream.host_str().unwrap_or(""))
        {
            return Err("expected an HTTPS origin and a loopback LiteLLM HTTP origin".into());
        }
        let models = csv("AI_ACCESS_MODELS");
        if models.is_empty()
            || models
                .iter()
                .enumerate()
                .any(|(i, v)| !bounded_id(v, 200, true) || models[..i].contains(v))
        {
            return Err("AI_ACCESS_MODELS requires unique model identifiers".into());
        }
        let release = env::var("AI_ACCESS_CODEX_RELEASE").unwrap_or_default();
        let path = env::var("AI_ACCESS_CODEX_CATALOG").unwrap_or_default();
        let codex_models = csv("AI_ACCESS_CODEX_MODELS");
        let codex = if release.is_empty() && path.is_empty() && codex_models.is_empty() {
            None
        } else {
            if (!codex_models.is_empty() && codex_models != models)
                || release.is_empty()
                || !Path::new(&path).is_absolute()
            {
                return Err("invalid Codex configuration".into());
            }
            let metadata = std::fs::symlink_metadata(&path)?;
            if !metadata.is_file() || metadata.len() > 1024 * 1024 {
                return Err("invalid Codex catalog file".into());
            }
            let catalog: Value = serde_json::from_slice(&std::fs::read(path)?)?;
            let entries = catalog["models"]
                .as_array()
                .ok_or("invalid Codex catalog")?;
            if entries.len() != models.len()
                || entries.iter().zip(&models).any(|(e, m)| {
                    e["slug"].as_str() != Some(m.as_str())
                        || !e["upgrade"].is_null()
                        || e["base_instructions"].as_str().is_none_or(str::is_empty)
                        || e["context_window"].as_i64().unwrap_or(0) < 4096
                        || e["supported_in_api"] != true
                })
            {
                return Err("invalid Codex model catalog".into());
            }
            Some((release, catalog))
        };
        let issuer = endpoint(&required("AI_ACCESS_ISSUER")?, "https")?;
        let realm = issuer
            .path()
            .rsplit_once("/realms/")
            .ok_or("expected realm issuer URL")?
            .1;
        if realm.is_empty() || realm.contains('/') {
            return Err("expected realm issuer URL".into());
        }
        let mcp_url = env::var("AI_ACCESS_MCP_URL").unwrap_or_default();
        let mcp_codex = env::var("AI_ACCESS_MCP_CODEX_CLIENT").unwrap_or_default();
        let mcp_claude = env::var("AI_ACCESS_MCP_CLAUDE_CLIENT").unwrap_or_default();
        let mcp = if mcp_url.is_empty() && mcp_codex.is_empty() && mcp_claude.is_empty() {
            Value::Null
        } else {
            let resource = endpoint(&mcp_url, "https")?;
            if resource.path() != "/company-mcp"
                || !bounded_id(&mcp_codex, 100, false)
                || !bounded_id(&mcp_claude, 100, false)
                || mcp_codex == mcp_claude
            {
                return Err("invalid MCP access policy".into());
            }
            serde_json::json!({"version":1,"url":mcp_url,"issuer":issuer.as_str(),"scope":"company.resources","resource_mode":"all_owned_bindings","codex_client_id":mcp_codex,"claude_client_id":mcp_claude,"codex_callback_port":18431,"claude_callback_port":18432})
        };
        let roles = csv("AI_ACCESS_REQUIRED_ROLES");
        let environment = env::var("AI_ACCESS_ENVIRONMENT").unwrap_or_else(|_| "dev".into());
        if roles.is_empty() || !matches!(environment.as_str(), "dev" | "test" | "production") {
            return Err("invalid directory role or environment configuration".into());
        }
        let control_origins = csv("AI_ACCESS_CONTROL_ORIGINS");
        for item in &control_origins {
            if endpoint(item, "https")?.path() != "/" {
                return Err("invalid control origin".into());
            }
        }
        let approval_path =
            env::var("AI_ACCESS_APPROVAL_PATH").unwrap_or_else(|_| "/company-ai/setup".into());
        if !matches!(
            approval_path.as_str(),
            "/company-ai/setup" | "/company-ai/portal/"
        ) {
            return Err("invalid approval path".into());
        }
        Ok(Self {
            admin_roles: csv("AI_ACCESS_ADMIN_ROLES"),
            audience: env::var("AI_ACCESS_OIDC_AUDIENCE")
                .ok()
                .filter(|v| !v.is_empty()),
            control_origins,
            approval_path,
            listen,
            dsn,
            schema,
            upstream,
            master_key: required("AI_ACCESS_MASTER_KEY")?,
            environment,
            models,
            codex,
            mcp,
            origin: origin.origin().ascii_serialization(),
            allow: networks("AI_ACCESS_INFERENCE_CIDRS")?,
            deny: networks("AI_ACCESS_INFERENCE_DENY_CIDRS")?,
            bridge: env::var("AI_ACCESS_BRIDGE_KEY")
                .ok()
                .filter(|s| !s.is_empty()),
            proxy: env::var("AI_ACCESS_NETWORK_PROXY_KEY")
                .ok()
                .filter(|s| !s.is_empty()),
            issuer,
            directory_client: required("AI_ACCESS_DIRECTORY_CLIENT")?,
            directory_secret: required("AI_ACCESS_DIRECTORY_SECRET")?,
            role_client: required("AI_ACCESS_ROLE_CLIENT_UUID")?,
            roles,
        })
    }
}
