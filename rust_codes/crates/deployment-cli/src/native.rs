//! Run explicitly selected native services with the existing TOML service sections.
use crate::config::{self, Result, Settings};
use clap::{Args, Subcommand, ValueEnum};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    process::Command,
};

mod dev;
mod environment;
mod promotion;
mod supervisor;
use environment::{
    child_command, normalize_database_urls, put, service_environment, value, workflow_environment,
};
use supervisor::run_group;

#[derive(Args)]
pub(super) struct Native {
    /// Directory containing the built binaries. Defaults to the launcher's directory.
    #[arg(long, global = true)]
    bin_dir: Option<PathBuf>,
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Run an isolated development-site unit from its existing private JSON snapshots.
    Dev(dev::Dev),
    /// Verify the WebUI file-sync receipt and the promoted PostgreSQL database before startup.
    VerifyPromotion(promotion::Options),
    /// Start the specified services. A group terminates together on shutdown or a failed child.
    Run {
        #[arg(value_enum, required = true)]
        services: Vec<Service>,
        /// Enable the authenticated WebUI Company AI bridge and use its shared loopback proof.
        #[arg(long)]
        company_ai_bridge: bool,
        /// Address of the ingress that appends its observed client to X-Forwarded-For.
        #[arg(long, requires = "company_ai_bridge")]
        ai_proxy_peer: Option<IpAddr>,
        /// Claim only native-compatible graph jobs and skip the v31 compatibility process.
        #[arg(long)]
        native_only_worker: bool,
        /// Launch only Rust services. Connect to an independently operated Open WebUI host.
        #[arg(long, conflicts_with = "native_only_worker")]
        rust_only: bool,
    },
    /// Check or initialize the existing Agent and EIP workflow schemas and private state keys.
    Setup {
        #[arg(value_enum, required = true)]
        workflows: Vec<Workflow>,
        /// Upgrade schemas and initialize missing keys for empty stores.
        #[arg(long)]
        apply: bool,
    },
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum RunMode {
    Mixed,
    NativeWorker,
    RustOnly,
}

#[derive(Clone, Copy, ValueEnum)]
enum Workflow {
    Agent,
    Eip,
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
enum Service {
    Listener,
    Host,
    Gateway,
    Identity,
    Chat,
    Agent,
    Worker,
    Eip,
    Management,
    Usage,
    Mcp,
    McpAuthority,
}
impl Service {
    fn section(self) -> &'static str {
        match self {
            Self::Gateway => "company_ai_access",
            Self::Management => "identity",
            Self::Usage => "ai_usage",
            Self::Mcp => "company_mcp",
            _ => "webui",
        }
    }
    fn binary(self) -> &'static str {
        match self {
            Self::Listener => "openwebui-listener",
            Self::Host => "python3",
            Self::Gateway => "model-gateway",
            Self::Identity => "webui-identity",
            Self::Chat => "visionnaire-chat",
            Self::Agent => "company-agent-http",
            Self::Worker => "company-agent-worker",
            Self::Eip => "eip-workbench",
            Self::Management => "management-api",
            Self::Usage => "ai-usage",
            Self::Mcp | Self::McpAuthority => "company-mcp",
        }
    }
    fn listen(self) -> Option<(&'static str, u16)> {
        Some(match self {
            Self::Gateway => ("RUST_MODEL_GATEWAY_LISTEN", 18013),
            Self::Identity => ("RUST_WEBUI_IDENTITY_LISTEN", 18083),
            Self::Chat => ("RUST_VISIONNAIRE_CHAT_LISTEN", 18082),
            Self::Agent => ("COMPANY_AGENT_HTTP_LISTEN", 18091),
            Self::Worker => ("RUST_AGENT_WORKER_METRICS_LISTEN", 18094),
            Self::Eip => ("RUST_EIP_WORKBENCH_LISTEN", 18093),
            Self::Management => ("RUST_MANAGEMENT_LISTEN", 18005),
            Self::Usage => ("RUST_AI_USAGE_LISTEN", 18012),
            _ => return None,
        })
    }
}
fn port(s: &str) -> Result<u16> {
    s.parse::<u16>().ok().filter(|p| *p > 0).ok_or(())
}
fn socket(raw: &str) -> Result<SocketAddr> {
    raw.parse::<SocketAddr>()
        .ok()
        .filter(|s| s.ip().is_loopback() && s.port() != 0)
        .ok_or(())
}
fn http_port(raw: &str) -> Result<u16> {
    port(
        raw.trim_end_matches('/')
            .strip_prefix("http://127.0.0.1:")
            .ok_or(())?,
    )
}
fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}
struct Group<'a> {
    config: &'a Settings,
    wanted: BTreeSet<Service>,
    ports: BTreeMap<Service, u16>,
    public: u16,
    private: Option<u16>,
    host: Option<u16>,
    proof: Option<String>,
    bridge_url: Option<String>,
    proxy: Option<IpAddr>,
}
impl<'a> Group<'a> {
    fn build(
        cfg: &'a Settings,
        services: &[Service],
        bridge: bool,
        proxy: Option<IpAddr>,
    ) -> Result<Self> {
        let wanted: BTreeSet<_> = services.iter().copied().collect();
        if wanted.len() != services.len()
            || bridge && !wanted.contains(&Service::Listener)
            || proxy.is_some_and(|p| !p.is_loopback())
        {
            return Err(());
        }
        let web = |k| value(cfg, "webui", k);
        let gateway = |k| value(cfg, "company_ai_access", k);
        if wanted
            .iter()
            .any(|s| matches!(s, Service::Host | Service::Listener | Service::Identity))
            && (web("WEBUI_URL").as_deref() == Some(dev::ORIGIN)
                || web("OAUTH_CLIENT_ID").as_deref() == Some("open-webui-dev"))
        {
            eprintln!("Use native dev webui for the isolated development site.");
            return Err(());
        }
        if wanted.contains(&Service::Gateway)
            && gateway("AI_ACCESS_ORIGIN").as_deref() == Some(dev::ORIGIN)
        {
            eprintln!("Use native dev ai-access for the isolated development site.");
            return Err(());
        }
        let listener = wanted.contains(&Service::Listener);
        let public = if listener {
            port(&web("WEBUI_PORT").unwrap_or_else(|| "8080".into()))?
        } else {
            8080
        };
        let needs_host = wanted.contains(&Service::Host)
            || listener
            || wanted.iter().any(|s| {
                matches!(
                    s,
                    Service::Agent | Service::Identity | Service::McpAuthority | Service::Eip
                )
            });
        let host = if !needs_host {
            None
        } else if let Some(configured) = web("RUST_WEBUI_HOST_PORT") {
            Some(port(&configured)?)
        } else {
            web("COMPANY_AGENT_WEBUI_URL")
                .map(|v| http_port(&v))
                .transpose()?
                .or_else(|| wanted.contains(&Service::Host).then_some(28080))
        };
        let private = if listener {
            web("COMPANY_AGENT_VISIONNAIRE_PORT")
                .map(|v| port(&v))
                .transpose()?
                .or_else(|| wanted.contains(&Service::Chat).then_some(28082))
        } else {
            None
        };
        if wanted.contains(&Service::Listener)
            && (host.is_none()
                || host == Some(public)
                || host == private
                || private == Some(public))
        {
            return Err(());
        }
        let bridge = bridge
            || wanted.contains(&Service::Listener)
                && web("AI_ACCESS_ENABLED").as_deref() == Some("true");
        let bridge_url = if bridge && !wanted.contains(&Service::Gateway) {
            web("AI_ACCESS_BRIDGE_URL")
        } else {
            None
        };
        if let Some(target) = &bridge_url {
            http_port(target)?;
        }
        let mut occupied = BTreeSet::new();
        if wanted.contains(&Service::Listener) {
            occupied.insert(public);
            if let Some(p) = private {
                occupied.insert(p);
            }
        }
        if let Some(raw) = host {
            occupied.insert(raw);
        }
        let mut ports = BTreeMap::new();
        for &svc in &wanted {
            let p = if let Some((key, default)) = svc.listen() {
                let raw = value(cfg, svc.section(), key)
                    .unwrap_or_else(|| format!("127.0.0.1:{default}"));
                let a = socket(&raw)?;
                if a.ip() != IpAddr::V4(std::net::Ipv4Addr::LOCALHOST) {
                    return Err(());
                }
                a.port()
            } else if matches!(svc, Service::Mcp | Service::McpAuthority) {
                let (key, default) = if svc == Service::Mcp {
                    ("COMPANY_MCP_PORT", 18090)
                } else {
                    ("COMPANY_MCP_AUTHORITY_PORT", 18092)
                };
                port(&value(cfg, svc.section(), key).unwrap_or_else(|| default.to_string()))?
            } else {
                continue;
            };
            if !occupied.insert(p) {
                return Err(());
            }
            ports.insert(svc, p);
        }
        let mut proof = None;
        let mut resolved = bridge_url;
        if bridge {
            let web_key = web("AI_ACCESS_BRIDGE_KEY");
            let backend_key = gateway("AI_ACCESS_BRIDGE_KEY");
            if web_key.is_some() && backend_key.is_some() && web_key != backend_key {
                return Err(());
            }
            let key = web_key
                .or(backend_key)
                .filter(|s| s.len() >= 32 && s.bytes().all(|c| (33..=126).contains(&c)))
                .ok_or(())?;
            if let Some(&bound) = ports.get(&Service::Gateway) {
                resolved = Some(url(bound));
            } else if resolved.is_none() {
                resolved = Some(url(socket(
                    &gateway("RUST_MODEL_GATEWAY_LISTEN")
                        .unwrap_or_else(|| "127.0.0.1:18013".into()),
                )?
                .port()));
            }
            proof = Some(key);
        }
        Ok(Self {
            config: cfg,
            wanted,
            ports,
            public,
            private,
            host,
            proof,
            bridge_url: resolved,
            proxy,
        })
    }
    fn base(&self, service: Service) -> Option<String> {
        self.ports.get(&service).copied().map(url)
    }
    fn command(&self, dir: &Path, svc: Service, mode: RunMode) -> Result<Command> {
        let mut section = service_environment(self.config, svc)?;
        if matches!(
            svc,
            Service::Agent | Service::Chat | Service::Worker | Service::McpAuthority | Service::Eip
        ) && let Some(dsn) = section.get("DATABASE_URL").cloned()
        {
            put(&mut section, "COMPANY_AGENT_DATABASE_URL", dsn.clone());
            if matches!(svc, Service::Eip | Service::McpAuthority)
                || self.wanted.contains(&Service::Eip)
            {
                put(&mut section, "EIP_DATABASE_URL", dsn);
            }
        }
        if matches!(svc, Service::Agent | Service::Eip)
            && let Some(origin) = section.get("WEBUI_URL").cloned()
        {
            put(&mut section, "EIP_WEBUI_ORIGIN", origin);
        }
        if let Some((key, _)) = svc.listen() {
            section.insert(key.into(), format!("127.0.0.1:{}", self.ports[&svc]));
        }
        if let Some(host) = self.host {
            match svc {
                Service::Listener => {
                    section.insert("RUST_WEBUI_HOST_PORT".into(), host.to_string());
                }
                Service::Agent | Service::Identity | Service::McpAuthority | Service::Eip => {
                    section.insert("COMPANY_AGENT_WEBUI_URL".into(), url(host));
                }
                _ => {}
            }
        }
        if svc == Service::Listener {
            section.insert("WEBUI_PORT".into(), self.public.to_string());
            if let Some(p) = self.private {
                section.insert("COMPANY_AGENT_VISIONNAIRE_PORT".into(), p.to_string());
            }
            if let Some(p) = self.ports.get(&Service::Chat) {
                section.insert("RUST_WEBUI_PRIVATE_HOST_PORT".into(), p.to_string());
            }
            for (service, key) in [
                (Service::Agent, "COMPANY_AGENT_HTTP_BASE"),
                (Service::McpAuthority, "COMPANY_MCP_HTTP_BASE"),
                (Service::Eip, "RUST_EIP_WORKBENCH_BASE"),
                (Service::Identity, "RUST_WEBUI_IDENTITY_BASE"),
            ] {
                if let Some(base) = self.base(service) {
                    section.insert(key.into(), base);
                }
            }
            if let Some(proof) = &self.proof {
                section.insert("AI_ACCESS_ENABLED".into(), "true".into());
                section.insert("AI_ACCESS_BRIDGE_KEY".into(), proof.clone());
                section.insert(
                    "AI_ACCESS_BRIDGE_URL".into(),
                    self.bridge_url.clone().ok_or(())?,
                );
                if let Some(ip) = self.proxy {
                    section.insert("RUST_WEBUI_AI_PROXY_PEER".into(), ip.to_string());
                }
            }
        }
        if svc == Service::Gateway
            && let Some(proof) = &self.proof
        {
            section.insert("AI_ACCESS_BRIDGE_KEY".into(), proof.clone());
        }
        if svc == Service::Agent {
            if let Some(base) = self.base(Service::Worker) {
                section.insert("RUST_AGENT_WORKER_METRICS_BASE".into(), base);
            }
            if let Some(base) = self.base(Service::Eip) {
                section.insert("RUST_AGENT_EIP_METRICS_BASE".into(), base);
            }
        }
        if svc == Service::Identity
            && let Some(base) = self.base(Service::Management)
        {
            section.insert("RUST_VISIONNAIRE_IDENTITY_BASE".into(), base);
        }
        if svc == Service::Management {
            put(
                &mut section,
                "BFF_MANAGEMENT_API_URL",
                self.base(svc).ok_or(())?,
            );
            if self.wanted.contains(&Service::Chat) && self.wanted.contains(&Service::Listener) {
                section.insert(
                    "BFF_CHAT_API_URL".into(),
                    format!("{}/api/visionnaire/chat", url(self.private.ok_or(())?)),
                );
            }
            if let Some(base) = self.base(Service::Gateway) {
                section.insert("BFF_AI_ACCESS_API_URL".into(), base);
            }
            if let Some(base) = self.base(Service::Usage) {
                section.insert("BFF_AI_USAGE_API_URL".into(), base);
            }
        }
        if svc == Service::Mcp
            && let Some(base) = self.base(Service::McpAuthority)
        {
            section.insert(
                "COMPANY_MCP_BACKEND_URL".into(),
                format!("{base}/internal/company-mcp"),
            );
        }
        if svc == Service::McpAuthority
            && let Some(host) = self.host
        {
            put(
                &mut section,
                "COMPANY_MCP_RESOURCE_ADAPTER_URL",
                format!("{}/internal/company-mcp", url(host)),
            );
        }
        if matches!(svc, Service::Eip | Service::Worker | Service::Host) {
            put(
                &mut section,
                "RUST_EIP_BIN_DIR",
                dir.to_string_lossy().to_string(),
            );
        }
        normalize_database_urls(&mut section);
        if svc == Service::Worker {
            environment::worker_credentials(self.config, &mut section, mode == RunMode::Mixed)?;
        }
        if svc == Service::Worker && self.wanted.contains(&Service::Host) {
            if let Some(python) = value(self.config, "webui", "RUST_WEBUI_PYTHON") {
                put(&mut section, "COMPANY_AGENT_GRAPH_PYTHON", python);
            }
        }
        if mode == RunMode::RustOnly {
            // Drop compatibility destinations even when present in a reused mixed-mode TOML.
            // child_command clears the inherited environment before installing these values.
            for key in [
                "RUST_EIP_HOST_SOCKET",
                "RUST_AGENT_PIPE_SOCKET",
                "RUST_AGENT_WEBUI_EVENT_SOCKET",
                "COMPANY_AGENT_GRAPH_PYTHON",
                "RUST_WEBUI_PYTHON",
                "RUST_WEBUI_ADAPTER_DIR",
                "PYTHONPATH",
            ] {
                section.remove(key);
            }
            if svc == Service::Chat {
                section.insert("RUST_WEBUI_NATIVE_MODELS".into(), "true".into());
                section.insert("RUST_AGENT_NATIVE_ONLY".into(), "true".into());
                if !section.contains_key("RUST_WEBUI_PROVIDER_KEY") {
                    // Personal usage through the BFF remains independent of the private provider.
                    section.remove("RUST_WEBUI_USAGE_FUNCTIONS");
                    section.remove("LITELLM_USAGE_READER_KEY");
                }
            }
            if svc == Service::McpAuthority {
                section.insert("RUST_MCP_REQUIRE_NATIVE_WORKER".into(), "true".into());
            }
        }
        if (svc == Service::Eip && !section.contains_key("RUST_EIP_HOST_SOCKET"))
            || (svc == Service::Worker && mode != RunMode::Mixed)
        {
            for key in [
                "OFFICIAL_DOCUMENT_LITELLM_API_KEY",
                "OFFICIAL_DOCUMENT_LITELLM_BASE_URL",
            ] {
                if let Some(v) = value(self.config, "webui", key) {
                    section.insert(key.into(), v);
                }
            }
        }
        if svc == Service::Host {
            let origin = self.host.ok_or(())?;
            let cwd = env::current_dir().map_err(|_| ())?;
            let adapters = section
                .get("RUST_WEBUI_ADAPTER_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| cwd.join("rust_codes/crates/eip-workbench/host"));
            let adapters = adapters.canonicalize().map_err(|_| ())?;
            if !adapters.join("serve_host.py").is_file()
                || !section.contains_key("RUST_EIP_HOST_SOCKET")
            {
                return Err(());
            }
            if self.wanted.contains(&Service::Chat)
                && !section.contains_key("RUST_AGENT_PIPE_SOCKET")
            {
                return Err(());
            }
            let mut modules = vec![adapters, cwd];
            if let Some(existing) = section.get("PYTHONPATH") {
                modules.extend(env::split_paths(existing));
            }
            section.insert(
                "PYTHONPATH".into(),
                env::join_paths(modules)
                    .map_err(|_| ())?
                    .into_string()
                    .map_err(|_| ())?,
            );
            section.insert("RUST_WEBUI_HOST_PORT".into(), origin.to_string());
            section
                .entry("RUST_EIP_SCHEDULER".into())
                .or_insert_with(|| "1".into());
            if self.wanted.contains(&Service::Worker) {
                section.insert("RUST_AGENT_EXTERNAL_WORKER".into(), "1".into());
            }
            let python = section
                .remove("RUST_WEBUI_PYTHON")
                .unwrap_or_else(|| svc.binary().into());
            let mut host = child_command(Path::new(""), &python, section);
            host.args(["-m", "serve_host"]);
            return Ok(host);
        }
        let mut command = child_command(dir, svc.binary(), section);
        if svc == Service::McpAuthority {
            command.arg("authority");
        }
        if svc == Service::Worker && mode != RunMode::Mixed {
            command.arg("--native-only");
        }
        Ok(command)
    }
}
pub(super) fn execute(native: Native, path: Option<&Path>) -> Result<()> {
    let directory = match native.bin_dir {
        Some(d) => std::fs::canonicalize(d).map_err(|_| ())?,
        None => env::current_exe()
            .map_err(|_| ())?
            .parent()
            .ok_or(())?
            .to_path_buf(),
    };
    if let Action::Dev(profile) = native.action {
        if path.is_some() {
            return Err(());
        }
        return dev::execute(profile, &directory);
    }
    let cfg = config::read(&config::file_path(path)?)?;
    match native.action {
        Action::Dev(_) => unreachable!(),
        Action::VerifyPromotion(args) => {
            promotion::check(&cfg, &args).map_err(|e| eprintln!("{e}"))
        }
        Action::Run {
            services,
            company_ai_bridge,
            ai_proxy_peer,
            native_only_worker,
            rust_only,
        } => {
            if rust_only && services.contains(&Service::Host) {
                eprintln!(
                    "--rust-only uses an external Open WebUI. Set RUST_WEBUI_HOST_PORT and omit host."
                );
                return Err(());
            }
            if native_only_worker && !services.contains(&Service::Worker) {
                return Err(());
            }
            let group = Group::build(&cfg, &services, company_ai_bridge, ai_proxy_peer)?;
            let mode = if rust_only {
                RunMode::RustOnly
            } else if native_only_worker {
                RunMode::NativeWorker
            } else {
                RunMode::Mixed
            };
            if rust_only
                && group.host.is_none()
                && services.iter().any(|s| {
                    matches!(
                        s,
                        Service::Listener
                            | Service::Agent
                            | Service::Identity
                            | Service::McpAuthority
                            | Service::Eip
                    )
                })
            {
                eprintln!("Set RUST_WEBUI_HOST_PORT to the external Open WebUI listener.");
                return Err(());
            }
            let commands = services
                .into_iter()
                .map(|s| group.command(&directory, s, mode))
                .collect::<Result<Vec<_>>>()?;
            run_group(commands)
        }
        Action::Setup { workflows, apply } => {
            let section = workflow_environment(&cfg)?;
            for w in workflows {
                let name = match w {
                    Workflow::Agent => "agent",
                    Workflow::Eip => "eip",
                };
                let steps: &[&str] = if apply {
                    &["upgrade", "init-keys"]
                } else {
                    &["check"]
                };
                for stage in steps {
                    if !child_command(&directory, "workflow-schema", section.clone())
                        .args([name, stage])
                        .status()
                        .map_err(|_| ())?
                        .success()
                    {
                        return Err(());
                    }
                }
            }
            Ok(())
        }
    }
}
