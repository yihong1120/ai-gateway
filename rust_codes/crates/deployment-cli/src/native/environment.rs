//! Project each service's configuration and runtime credentials into its child process.
use super::Service;
use crate::config::{Result, Settings};
use std::{collections::BTreeMap, env, path::Path, process::Command};
type Env = BTreeMap<String, String>;

fn selected(settings: &Settings, section: &str) -> Result<Env> {
    let mut out = settings.get(section).ok_or(())?.clone();
    for (key, v) in &mut out {
        if let Ok(value) = env::var(key) {
            *v = value
        }
    }
    Ok(out)
}
pub(super) fn normalize_database_urls(out: &mut Env) {
    for (name, dsn) in out {
        if !name.ends_with("DATABASE_URL") {
            continue;
        }
        if let Some(rest) = dsn
            .strip_prefix("postgresql+asyncpg://")
            .or_else(|| dsn.strip_prefix("postgresql+psycopg://"))
        {
            *dsn = format!("postgresql://{rest}");
        }
    }
}
pub(super) fn value(cfg: &Settings, section: &str, key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .or_else(|| cfg.get(section)?.get(key).cloned())
        .filter(|s| !s.is_empty())
}
pub(super) fn put(section: &mut Env, key: &str, v: impl Into<String>) {
    section
        .entry(key.into())
        .or_insert_with(|| env::var(key).ok().unwrap_or_else(|| v.into()));
}
pub(super) fn child_command(dir: &Path, binary: &str, section: Env) -> Command {
    let mut c = Command::new(dir.join(binary));
    c.env_clear();
    for key in [
        "PATH",
        "HOME",
        "LANG",
        "LC_ALL",
        "TZ",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "XDG_RUNTIME_DIR",
    ] {
        if let Some(v) = env::var_os(key) {
            c.env(key, v);
        }
    }
    c.envs(section).env("PYTHON_DOTENV_DISABLED", "1");
    c
}
// These services replace routes that originally ran inside the WebUI process.
fn storage_backend(key: &str) -> Option<&'static str> {
    if key.starts_with("S3_") || key.starts_with("AWS_") {
        return Some("s3");
    }
    if key.starts_with("GCS_")
        || matches!(
            key,
            "GOOGLE_APPLICATION_CREDENTIALS"
                | "GOOGLE_APPLICATION_CREDENTIALS_JSON"
                | "GOOGLE_SERVICE_ACCOUNT"
                | "GOOGLE_SERVICE_ACCOUNT_KEY"
                | "GOOGLE_BUCKET"
                | "GOOGLE_SKIP_SIGNATURE"
        )
    {
        return Some("gcs");
    }
    if key.starts_with("AZURE_STORAGE_")
        || matches!(
            key,
            "AZURE_CLIENT_ID"
                | "AZURE_CLIENT_SECRET"
                | "AZURE_TENANT_ID"
                | "AZURE_FEDERATED_TOKEN_FILE"
                | "AZURE_AUTHORITY_HOST"
                | "IDENTITY_ENDPOINT"
                | "IDENTITY_HEADER"
                | "IMDS_ENDPOINT"
        )
    {
        return Some("azure");
    }
    None
}

fn webui_field(service: Service, key: &str) -> bool {
    if service == Service::Host {
        return true; // The external WebUI host owns its full TOML section.
    }
    if service == Service::Listener {
        return listener_field(key);
    }
    if service == Service::Identity {
        return matches!(
            key,
            "DATABASE_URL"
                | "COMPANY_AGENT_WEBUI_URL"
                | "RUST_VISIONNAIRE_IDENTITY_BASE"
                | "OPENID_PROVIDER_URL"
                | "WEBUI_SECRET_KEY"
                | "OAUTH_SESSION_TOKEN_ENCRYPTION_KEY"
                | "REDIS_URL"
                | "REDIS_KEY_PREFIX"
                | "WEBUI_URL"
                | "EIP_WEBUI_ORIGIN"
                | "OAUTH_CLIENT_ID"
                | "OAUTH_CLIENT_SECRET"
                | "OAUTH_TOKEN_ENDPOINT_AUTH_METHOD"
        );
    }
    let common = matches!(
        key,
        "DATABASE_URL"
            | "COMPANY_AGENT_DATABASE_URL"
            | "COMPANY_AGENT_DB_SCHEMA"
            | "EIP_DATABASE_URL"
            | "EIP_DB_SCHEMA"
            | "DATA_DIR"
            | "COMPANY_AGENT_CONFIG"
            | "WEBUI_URL"
    );
    let host = matches!(key, "COMPANY_AGENT_WEBUI_URL" | "EIP_WEBUI_ORIGIN");
    let nas = matches!(
        key,
        "COMPANY_AGENT_NAS_URL" | "COMPANY_AGENT_NAS_CONNECT_URL"
    );
    let billing = matches!(key, "OPENAI_API_BASE_URLS" | "OPENAI_API_KEYS");
    match service {
        Service::Agent => {
            common
                || host
                || nas
                || billing
                || matches!(
                    key,
                    "RUST_AGENT_EIP_METRICS_BASE"
                        | "RUST_AGENT_WORKER_METRICS_BASE"
                        | "EIP_AUTOMATION_KEY_FILE"
                )
        }
        Service::McpAuthority => {
            common
                || host
                || nas
                || key.starts_with("COMPANY_MCP_")
                || matches!(
                    key,
                    "OPENID_PROVIDER_URL" | "COMPANY_AGENT_OCR_URL" | "EIP_AUTOMATION_KEY_FILE"
                )
        }
        Service::Eip => {
            common
                || host
                || key.starts_with("EIP_")
                || matches!(
                    key,
                    "RUST_EIP_HOST_SOCKET"
                        | "RUST_EIP_BIN_DIR"
                        | "RUST_EIP_DOCUMENT_VALVES_FILE"
                        | "STORAGE_PROVIDER"
                        | "OFFICIAL_DOCUMENT_LITELLM_API_KEY"
                )
        }
        Service::Chat => {
            common
                || billing
                || storage_backend(key).is_some()
                || matches!(
                    key,
                    "RUST_WEBUI_PROVIDER_KEY"
                        | "RUST_EIP_DOCUMENT_VALVES_FILE"
                        | "RUST_WEBUI_BILLED_MODELS"
                        | "RUST_WEBUI_BILLING_PROVIDER"
                        | "RUST_WEBUI_NATIVE_MODELS"
                        | "RUST_AGENT_NATIVE_ONLY"
                        | "RAG_FILE_MAX_SIZE"
                        | "STORAGE_PROVIDER"
                        | "UPLOAD_DIR"
                        | "DATABASE_SCHEMA"
                        | "COMPANY_AGENT_VISIONNAIRE_AUDIENCE"
                        | "COMPANY_AGENT_NAS_URL"
                        | "OPENID_PROVIDER_URL"
                        | "OAUTH_SUB_CLAIM"
                        | "ENABLE_PERSISTENT_CONFIG"
                        | "ENABLE_OAUTH_PERSISTENT_CONFIG"
                        | "ENABLE_PLUGINS"
                        | "ENABLE_FUNCTIONS"
                        | "BYPASS_ADMIN_ACCESS_CONTROL"
                        | "ENABLE_ADMIN_WORKSPACE_CONTENT_ACCESS"
                        | "BYPASS_MODEL_ACCESS_CONTROL"
                        | "RUST_AGENT_PIPE_SOCKET"
                        | "RUST_WEBUI_USAGE_FUNCTIONS"
                        | "LITELLM_USAGE_READER_KEY"
                        | "LITELLM_USAGE_BASE_URL"
                        | "LITELLM_DAILY_BUDGET_USD"
                        | "AI_USAGE_LOCAL_MODEL_NAMES"
                )
        }
        // The legacy document and graph bridges load their WebUI environment in this process.
        Service::Worker => {
            !key.starts_with("AI_ACCESS_")
                && !matches!(key, "LITELLM_USAGE_READER_KEY" | "RUST_WEBUI_PROVIDER_KEY")
                && (!key.starts_with("COMPANY_MCP_")
                    || matches!(
                        key,
                        "COMPANY_MCP_ENABLED"
                            | "COMPANY_MCP_ORIGIN"
                            | "COMPANY_MCP_ISSUER"
                            | "COMPANY_MCP_CLIENTS"
                            | "COMPANY_MCP_ALLOWED_CIDRS"
                            | "COMPANY_MCP_EIP_TRANSPORT_ACKNOWLEDGED"
                    ))
                && !matches!(
                    key,
                    "WEBUI_SECRET_KEY"
                        | "OAUTH_CLIENT_SECRET"
                        | "OAUTH_SESSION_TOKEN_ENCRYPTION_KEY"
                        | "OAUTH_CLIENT_INFO_ENCRYPTION_KEY"
                )
        }
        _ => false,
    }
}
fn native_environment(section: &mut Env, service: Service) {
    for (key, value) in env::vars_os() {
        let (Ok(key), Ok(value)) = (key.into_string(), value.into_string()) else {
            continue;
        };
        let allowed = match service {
            Service::Listener
            | Service::Chat
            | Service::Identity
            | Service::Agent
            | Service::Eip
            | Service::McpAuthority => webui_field(service, &key),
            Service::Host => matches!(
                key.as_str(),
                "RUST_WEBUI_PYTHON"
                    | "RUST_WEBUI_ADAPTER_DIR"
                    | "RUST_EIP_BIN_DIR"
                    | "RUST_EIP_HOST_SOCKET"
                    | "RUST_AGENT_PIPE_SOCKET"
                    | "RUST_AGENT_EXTERNAL_WORKER"
                    | "RUST_EIP_SCHEDULER"
                    | "RUST_WEBUI_USAGE_FUNCTIONS"
            ),
            Service::Worker => matches!(
                key.as_str(),
                "RUST_AGENT_WEBUI_EVENT_SOCKET"
                    | "RUST_EIP_DOCUMENT_VALVES_FILE"
                    | "OFFICIAL_DOCUMENT_LITELLM_API_KEY"
                    | "OFFICIAL_DOCUMENT_LITELLM_BASE_URL"
                    | "RUST_EIP_HOST_SOCKET"
                    | "RUST_EIP_BIN_DIR"
                    | "COMPANY_AGENT_GRAPH_PYTHON"
                    | "COMPANY_AGENT_DATABASE_URL"
                    | "EIP_DATABASE_URL"
            ),
            Service::Gateway => {
                key.starts_with("AI_ACCESS_") || key == "RUST_MODEL_GATEWAY_WINDOWS_DIR"
            }
            Service::Usage => key.starts_with("AI_USAGE_") || key.starts_with("LITELLM_USAGE_"),
            Service::Mcp => {
                key.starts_with("COMPANY_MCP_") && !key.starts_with("COMPANY_MCP_INTROSPECTION_")
            }
            Service::Management => key.starts_with("BFF_"),
        };
        if allowed {
            section.insert(key, value);
        }
    }
}

fn listener_field(name: &str) -> bool {
    matches!(
        name,
        "DATABASE_URL"
            | "DATABASE_SCHEMA"
            | "WEBUI_PORT"
            | "RUST_WEBUI_HOST_PORT"
            | "RUST_WEBUI_PRIVATE_HOST_PORT"
            | "COMPANY_AGENT_VISIONNAIRE_PORT"
            | "COMPANY_AGENT_HTTP_BASE"
            | "COMPANY_MCP_HTTP_BASE"
            | "RUST_EIP_WORKBENCH_BASE"
            | "RUST_WEBUI_IDENTITY_BASE"
            | "AI_ACCESS_ENABLED"
            | "AI_ACCESS_BRIDGE_URL"
            | "AI_ACCESS_BRIDGE_KEY"
            | "AI_ACCESS_FLUTTER_DIR"
            | "RUST_MODEL_GATEWAY_WINDOWS_DIR"
            | "RUST_WEBUI_AI_PROXY_PEER"
    )
}

/// Only a graph using encrypted valves or user OAuth connections needs the host's secrets.
pub(super) fn worker_credentials(
    cfg: &Settings,
    section: &mut Env,
    compatibility: bool,
) -> Result<()> {
    let external_servers = match section
        .get("COMPANY_AGENT_CONFIG")
        .filter(|v| !v.is_empty())
    {
        Some(path) => {
            let bytes = std::fs::read(path).map_err(|_| ())?;
            let config: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| ())?;
            config["mcp_servers"]
                .as_array()
                .is_some_and(|s| !s.is_empty())
        }
        None => false,
    };
    let encrypted = section
        .get("ENABLE_VALVE_ENCRYPTION")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let session_key = value(cfg, "webui", "OAUTH_SESSION_TOKEN_ENCRYPTION_KEY");
    if encrypted || (external_servers && (compatibility || session_key.is_none())) {
        if let Some(key) = value(cfg, "webui", "WEBUI_SECRET_KEY") {
            section.insert("WEBUI_SECRET_KEY".into(), key);
        }
    }
    if external_servers && compatibility {
        if let Some(key) = value(cfg, "webui", "OAUTH_CLIENT_INFO_ENCRYPTION_KEY") {
            section.insert("OAUTH_CLIENT_INFO_ENCRYPTION_KEY".into(), key);
        }
    }
    if external_servers {
        for key in [
            "OPENID_PROVIDER_URL",
            "OAUTH_CLIENT_ID",
            "OAUTH_TOKEN_ENDPOINT_AUTH_METHOD",
            "OAUTH_SESSION_TOKEN_ENCRYPTION_KEY",
            "OAUTH_CLIENT_SECRET",
        ] {
            if let Some(secret) = value(cfg, "webui", key) {
                section.insert(key.into(), secret);
            }
        }
    }
    Ok(())
}

pub(super) fn service_environment(cfg: &Settings, svc: Service) -> Result<Env> {
    let mut section = selected(cfg, svc.section())?;
    if svc.section() == "webui" {
        section.retain(|k, _| webui_field(svc, k));
    }
    native_environment(&mut section, svc);
    if svc == Service::Chat {
        if section
            .get("RUST_WEBUI_USAGE_FUNCTIONS")
            .map(String::as_str)
            != Some("1")
        {
            section.remove("LITELLM_USAGE_READER_KEY");
        }
        let provider = section.get("STORAGE_PROVIDER").cloned().unwrap_or_default();
        section.retain(|key, _| storage_backend(key).is_none_or(|backend| backend == provider));
    }
    Ok(section)
}
pub(super) fn workflow_environment(cfg: &Settings) -> Result<Env> {
    const KEYS: &[&str] = &[
        "DATABASE_URL",
        "COMPANY_AGENT_DATABASE_URL",
        "COMPANY_AGENT_DB_SCHEMA",
        "EIP_DATABASE_URL",
        "EIP_DB_SCHEMA",
        "DATA_DIR",
        "EIP_AUTOMATION_KEY_FILE",
    ];
    let mut section = selected(cfg, "webui")?;
    section.retain(|k, _| KEYS.contains(&k.as_str()));
    for &key in KEYS {
        if let Ok(v) = env::var(key) {
            section.insert(key.into(), v);
        }
    }
    normalize_database_urls(&mut section);
    Ok(section)
}
