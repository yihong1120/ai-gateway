use anyhow::Result;
use clap::Parser;
use openwebui_listener::{Ports, serve_with_profile};

/// Serve Open WebUI browser routes and its private Visionnaire BFF on loopback.
#[derive(Parser)]
struct Args {
    /// Apply the isolated DEV site HTTP policy.
    #[arg(long)]
    dev_site: bool,
    #[arg(long, env = "WEBUI_PORT", default_value_t = 8080)]
    browser_port: u16,
    #[arg(long, env = "COMPANY_AGENT_VISIONNAIRE_PORT")]
    private_port: Option<u16>,
    /// Port of the external Open WebUI host which retains the installation's session authority.
    #[arg(long, env = "RUST_WEBUI_HOST_PORT")]
    host_port: u16,
    /// Existing private upstream, if the host uses separate browser and BFF sockets.
    #[arg(long, env = "RUST_WEBUI_PRIVATE_HOST_PORT")]
    private_host_port: Option<u16>,
    /// Loopback origin of the optional native company-agent HTTP service.
    #[arg(long, env="COMPANY_AGENT_HTTP_BASE", value_parser=loopback_port)]
    agent_base: Option<u16>,
    /// Loopback origin of the native company-mcp authority serving authenticated browser paths.
    #[arg(long, env="COMPANY_MCP_HTTP_BASE", value_parser=loopback_port)]
    mcp_base: Option<u16>,
    #[arg(long, env="RUST_EIP_WORKBENCH_BASE", value_parser=loopback_port)]
    workbench_base: Option<u16>,
    #[arg(long, env="RUST_WEBUI_IDENTITY_BASE", value_parser=loopback_port)]
    identity_base: Option<u16>,
}

fn loopback_port(raw: &str) -> std::result::Result<u16, String> {
    let port = raw
        .trim_end_matches('/')
        .strip_prefix("http://127.0.0.1:")
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|p| *p > 0);
    port.ok_or_else(|| "supply a loopback HTTP origin with an explicit port".into())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::spawn(async move {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
        let _ = stop.send(true);
    });
    serve_with_profile(
        Ports {
            browser: args.browser_port,
            private: args.private_port,
            host: args.host_port,
            private_host: args.private_host_port,
            agent: args.agent_base,
            mcp: args.mcp_base,
            workbench: args.workbench_base,
            identity: args.identity_base,
        },
        args.dev_site,
        receiver,
    )
    .await
}
