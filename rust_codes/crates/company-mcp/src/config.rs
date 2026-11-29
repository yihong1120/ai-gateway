use crate::backend;
use anyhow::{ensure, Context, Result};
use ipnet::IpNet;
use reqwest::Url;
use std::collections::HashSet;
use std::env;

pub(crate) struct Settings {
    pub(crate) origin: String,
    pub(crate) issuer: String,
    pub(crate) resource: String,
    pub(crate) hosts: Vec<String>,
    pub(crate) clients: Vec<String>,
    pub(crate) networks: Vec<IpNet>,
    pub(crate) port: u16,
}

fn setting(name: &str) -> Result<String> {
    env::var(name).with_context(|| format!("set {name}"))
}

fn fixed_https(raw: &str, origin: bool) -> Result<Url> {
    let u = Url::parse(raw)?;
    ensure!(
        u.scheme() == "https"
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && !raw.ends_with('/')
            && (!origin || u.path() == "/"),
        "invalid fixed HTTPS origin or issuer"
    );
    Ok(u)
}

impl Settings {
    pub(crate) fn load() -> Result<Self> {
        ensure!(
            matches!(
                env::var("COMPANY_MCP_ENABLED")
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .as_str(),
                "true" | "1"
            ),
            "company MCP is disabled"
        );
        let origin = setting("COMPANY_MCP_ORIGIN")?;
        let issuer = setting("COMPANY_MCP_ISSUER")?
            .trim_end_matches('/')
            .to_owned();
        let u = fixed_https(&origin, true)?;
        fixed_https(&issuer, false)?;
        let authority = &u[url::Position::BeforeHost..url::Position::AfterPort];
        let hosts = if u.port().is_none() {
            vec![authority.to_string(), format!("{authority}:443")]
        } else {
            vec![authority.to_string()]
        };
        let clients: Vec<_> = setting("COMPANY_MCP_CLIENTS")?
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned)
            .collect();
        ensure!(
            !clients.is_empty()
                && clients
                    .iter()
                    .all(|v| v.len() <= 200 && !v.chars().any(char::is_whitespace))
                && clients.iter().collect::<HashSet<_>>().len() == clients.len(),
            "invalid approved OAuth clients"
        );
        let networks: Vec<IpNet> = setting("COMPANY_MCP_ALLOWED_CIDRS")?
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::parse)
            .collect::<Result<_, _>>()?;
        ensure!(
            !networks.is_empty()
                && networks
                    .iter()
                    .all(|n| n.prefix_len() > 0 && n.addr() == n.network()),
            "invalid approved networks"
        );
        let port = env::var("COMPANY_MCP_PORT")
            .unwrap_or_else(|_| "18090".into())
            .parse::<u16>()?;
        ensure!(port >= 1024, "invalid dedicated loopback port");
        Ok(Self {
            resource: format!("{origin}/company-mcp"),
            origin,
            issuer,
            hosts,
            clients,
            networks,
            port,
        })
    }
}

pub(super) fn backend_key() -> Result<String> {
    let key = setting("COMPANY_MCP_BACKEND_KEY")?;
    ensure!(
        (43..=256).contains(&key.len()) && !key.chars().any(char::is_whitespace),
        "invalid private backend key"
    );
    Ok(key)
}

pub(super) fn backend_from_env(endpoint_var: &str) -> Result<backend::Backend> {
    let url = Url::parse(
        &env::var(endpoint_var)
            .unwrap_or_else(|_| "http://127.0.0.1:8080/internal/company-mcp".into()),
    )?;
    ensure!(
        url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1")
            && url.port().is_some()
            && url.path() == "/internal/company-mcp"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none(),
        "invalid private loopback authority"
    );
    backend::Backend::new(url, backend_key()?)
}
