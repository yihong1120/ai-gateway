//! Launch the isolated DEV site from snapshots written by examples/deployment/dev/setup.py.
use super::{environment::child_command, supervisor::run_group};
use crate::config::{self, Result};
use clap::{Args, ValueEnum};
use std::{
    collections::BTreeMap,
    env, fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
    time::timeout,
};
use url::Url;

type Snapshot = BTreeMap<String, String>;
pub(super) const ORIGIN: &str = "https://ai-dev.changdar-server.mooo.com";
const ISSUER: &str = "https://changdar-server.mooo.com/keycloak/realms/visionnaire";
const LITELLM: &str = "http://127.0.0.1:14002";
const DEV_PROXY: Ipv4Addr = Ipv4Addr::new(100, 93, 178, 78);

#[derive(Args)]
pub(super) struct Dev {
    #[arg(value_enum)]
    service: Service,
    /// Verify the generated snapshot and required executables without starting a service.
    #[arg(long)]
    check: bool,
}
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Service {
    Webui,
    AiAccess,
    Litellm,
    Relay,
}

fn private_file(path: &Path) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| ())?;
    let meta = file.metadata().map_err(|_| ())?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(());
    }
    Ok(file)
}
fn snapshot(path: &Path) -> Result<Snapshot> {
    let values: Snapshot = serde_json::from_reader(private_file(path)?).map_err(|_| ())?;
    if values
        .iter()
        .any(|(k, v)| !config::valid_key(k) || v.contains('\0'))
    {
        return Err(());
    }
    Ok(values)
}
fn is_database(value: &str, name: &str) -> bool {
    Url::parse(value).is_ok_and(|dsn| {
        matches!(
            dsn.scheme(),
            "postgresql" | "postgresql+psycopg" | "postgresql+asyncpg"
        ) && dsn.host_str() == Some("127.0.0.1")
            && dsn.port() == Some(15432)
            && dsn.path() == format!("/{name}")
            && dsn.username() == name
            && dsn.query().is_none()
            && dsn.fragment().is_none()
    })
}
fn validate(service: Service, values: &Snapshot, data: &Path, dir: &Path) -> Result<()> {
    let v = |k: &str| values.get(k).map(String::as_str).unwrap_or("");
    let valid = match service {
        Service::Webui => {
            is_database(v("DATABASE_URL"), "openwebui_dev")
                && v("DATABASE_URL") == v("COMPANY_AGENT_DATABASE_URL")
                && v("DATABASE_URL") == v("EIP_DATABASE_URL")
                && Path::new(v("DATA_DIR")) == data.join("webui")
                && Path::new(v("COMPANY_AGENT_CONFIG")) == dir.join("company.json")
                && Path::new(v("EIP_AUTOMATION_KEY_FILE")) == dir.join("eip-automation.key")
                && v("OPENID_PROVIDER_URL") == format!("{ISSUER}/.well-known/openid-configuration")
                && v("OPENID_REDIRECT_URI") == format!("{ORIGIN}/oauth/oidc/callback")
                && v("WEBUI_URL") == ORIGIN
                && v("OAUTH_CLIENT_ID") == "open-webui-dev"
                && v("OAUTH_ROLES_CLAIM") == "dev_roles"
                && v("OAUTH_ALLOWED_ROLES") == "dev-user,dev-admin"
                && v("OAUTH_ADMIN_ROLES") == "dev-admin"
                && v("ENABLE_OAUTH_ROLE_MANAGEMENT") == "true"
                && v("ENABLE_LOGIN_FORM") == "false"
                && v("ENABLE_PASSWORD_AUTH") == "false"
                && v("ENABLE_OAUTH_PERSISTENT_CONFIG") == "false"
                && v("ENABLE_SIGNUP") == "false"
                && v("ENABLE_PERSISTENT_CONFIG") == "false"
                && v("OPENAI_API_BASE_URLS") == format!("{LITELLM}/v1")
                && v("OFFICIAL_DOCUMENT_LITELLM_BASE_URL") == format!("{LITELLM}/v1")
                && v("LITELLM_USAGE_BASE_URL") == LITELLM
                && (v("AI_ACCESS_ENABLED") != "true"
                    || v("AI_ACCESS_BRIDGE_URL") == "http://127.0.0.1:18083")
        }
        Service::AiAccess => {
            is_database(v("AI_ACCESS_DATABASE_URL"), "openwebui_dev")
                && v("AI_ACCESS_DB_SCHEMA") == "company_ai_access_dev"
                && v("AI_ACCESS_ENVIRONMENT") == "dev"
                && Path::new(v("AI_ACCESS_STATE_DIR")) == data.join("company-ai-access")
                && v("AI_ACCESS_ISSUER") == ISSUER
                && v("AI_ACCESS_ORIGIN") == ORIGIN
                && v("AI_ACCESS_LITELLM_URL") == LITELLM
                && v("AI_ACCESS_DIRECTORY_CLIENT") == "company-ai-access-dev-directory"
                && v("AI_ACCESS_REQUIRED_ROLES") == "dev-user,dev-admin"
                && v("AI_ACCESS_ADMIN_ROLES") == "dev-admin"
        }
        Service::Litellm => {
            is_database(v("DATABASE_URL"), "litellm_dev")
                && v("DATABASE_URL") == v("LITELLM_DATABASE_URL")
        }
        Service::Relay => true,
    };
    valid.then_some(()).ok_or(())
}
fn executable(file: &Path) -> Result<()> {
    let meta = fs::metadata(file).map_err(|_| ())?;
    (meta.is_file() && meta.mode() & 0o111 != 0)
        .then_some(())
        .ok_or(())
}
fn venv_tool(values: &Snapshot, name: &str) -> Result<PathBuf> {
    // setup.py writes the selected service venv first in PATH, including custom venv installations.
    let path = env::split_paths(values.get("PATH").ok_or(())?)
        .next()
        .ok_or(())?;
    if !path.is_absolute() {
        return Err(());
    }
    let file = path.join(name);
    executable(&file)?;
    Ok(file)
}
fn commands(service: Service, bin: &Path, home: &Path) -> Result<Vec<Command>> {
    let dir = home.join(".config/ai-gateway-dev");
    let meta = fs::symlink_metadata(&dir).map_err(|_| ())?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(());
    }
    let name = match service {
        Service::Webui => "webui",
        Service::AiAccess => "ai-access",
        Service::Litellm => "litellm",
        Service::Relay => return Err(()),
    };
    let mut values = snapshot(&dir.join(format!("{name}.json")))?;
    validate(
        service,
        &values,
        &home.join(".local/share/ai-gateway-dev"),
        &dir,
    )?;
    values.retain(|key, _| !key.starts_with("RUST_"));
    values.insert("PYTHONDONTWRITEBYTECODE".into(), "1".into());
    let mut out = match service {
        Service::Webui => {
            let company: serde_json::Value =
                serde_json::from_reader(private_file(&dir.join("company.json"))?)
                    .map_err(|_| ())?;
            let state = company
                .get("state_dir")
                .and_then(|v| v.as_str())
                .ok_or(())?;
            if Path::new(state) != home.join(".local/share/ai-gateway-dev/company_agent") {
                return Err(());
            }
            let python = venv_tool(&values, "python")?;
            let repo = env::current_dir().map_err(|_| ())?;
            let host = repo.join("rust_codes/crates/eip-workbench/host");
            if !host.join("eip_workbench_host.py").is_file()
                || !repo.join("examples/deployment/dev/app.py").is_file()
                || ![
                    "libdocument_workflow.so",
                    "libcompany_netask.so",
                    "libgateway_oidc.so",
                ]
                .iter()
                .all(|name| bin.join(name).is_file())
            {
                return Err(());
            }
            for name in ["openwebui-listener", "eip-scheduler"] {
                executable(&bin.join(name))?;
            }
            let mut listener_values = Snapshot::new();
            for key in [
                "DATABASE_URL",
                "DATABASE_SCHEMA",
                "AI_ACCESS_ENABLED",
                "AI_ACCESS_BRIDGE_URL",
                "AI_ACCESS_BRIDGE_KEY",
                "AI_ACCESS_FLUTTER_DIR",
                "WEBUI_URL",
            ] {
                if let Some(v) = values.get(key) {
                    listener_values.insert(key.into(), v.clone());
                }
            }
            listener_values.insert("RUST_WEBUI_AI_PROXY_PEER".into(), "127.0.0.1".into());
            let mut listener = child_command(bin, "openwebui-listener", listener_values);
            listener.args([
                "--dev-site",
                "--browser-port",
                "18082",
                "--host-port",
                "28084",
            ]);
            values.insert(
                "PYTHONPATH".into(),
                env::join_paths([host, repo])
                    .map_err(|_| ())?
                    .to_str()
                    .ok_or(())?
                    .into(),
            );
            values.insert("RUST_EIP_BIN_DIR".into(), bin.to_str().ok_or(())?.into());
            values.insert(
                "RUST_EIP_HOST_SOCKET".into(),
                dir.join("native-eip.sock").to_str().ok_or(())?.into(),
            );
            values.insert("RUST_EIP_SCHEDULER".into(), "1".into());
            let mut raw = child_command(Path::new(""), python.to_str().ok_or(())?, values);
            raw.args([
                "-m",
                "uvicorn",
                "eip_workbench_host:create_dev_app",
                "--factory",
                "--host",
                "127.0.0.1",
                "--port",
                "28084",
                "--workers",
                "1",
                "--forwarded-allow-ips",
                "127.0.0.1",
                "--ws-per-message-deflate",
                "false",
            ]);
            vec![raw, listener]
        }
        Service::AiAccess => {
            executable(&bin.join("model-gateway"))?;
            values.insert("RUST_MODEL_GATEWAY_LISTEN".into(), "127.0.0.1:18083".into());
            vec![child_command(bin, "model-gateway", values)]
        }
        Service::Litellm => {
            let tool = venv_tool(&values, "litellm")?;
            if !dir.join("litellm.yaml").is_file() {
                return Err(());
            }
            let mut command = child_command(Path::new(""), tool.to_str().ok_or(())?, values);
            command.args([
                "--config",
                "litellm.yaml",
                "--host",
                "127.0.0.1",
                "--port",
                "14002",
            ]);
            vec![command]
        }
        Service::Relay => unreachable!(),
    };
    for cmd in &mut out {
        cmd.current_dir(&dir);
    }
    Ok(out)
}

async fn relay() -> std::io::Result<()> {
    let server = TcpListener::bind(("100.96.17.117", 18082)).await?;
    serve_relay(
        server,
        IpAddr::V4(DEV_PROXY),
        SocketAddr::from(([127, 0, 0, 1], 18082)),
    )
    .await
}
async fn serve_relay(
    server: TcpListener,
    trusted: IpAddr,
    target: SocketAddr,
) -> std::io::Result<()> {
    loop {
        let (mut client, peer) = server.accept().await?;
        if peer.ip() != trusted {
            continue;
        }
        tokio::spawn(async move {
            if let Ok(Ok(mut webui)) =
                timeout(Duration::from_secs(10), TcpStream::connect(target)).await
            {
                let _ = timeout(
                    Duration::from_secs(3600),
                    copy_bidirectional(&mut client, &mut webui),
                )
                .await;
            }
        });
    }
}

pub(super) fn execute(profile: Dev, bin: &Path) -> Result<()> {
    if profile.service == Service::Relay {
        if profile.check {
            return Ok(());
        }
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| ())?
            .block_on(relay())
            .map_err(|_| ());
    }
    let home = PathBuf::from(env::var_os("HOME").ok_or(())?);
    if !home.is_absolute() {
        return Err(());
    }
    let cmds = commands(profile.service, bin, &home)?;
    if profile.check {
        if profile.service == Service::Webui {
            let probe = r#"import importlib.util as u, pathlib, sys
for module, library in [("_gateway_document", "document_workflow"), ("_gateway_netask", "company_netask"), ("_gateway_webui_identity", "gateway_oidc")]:
    spec = u.spec_from_file_location(module, pathlib.Path(sys.argv[1]) / ("lib" + library + ".so"))
    spec.loader.exec_module(u.module_from_spec(spec))"#;
            let ok = Command::new(cmds[0].get_program())
                .env_clear()
                .args(["-I", "-c", probe])
                .arg(bin)
                .status()
                .map_err(|_| ())?
                .success();
            if !ok {
                return Err(());
            }
        }
        println!("DEV snapshot and executables validated.");
        Ok(())
    } else {
        run_group(cmds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn relay_only_forwards_the_selected_peer_and_preserves_half_close() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let raw = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let target = raw.local_addr().unwrap();
            for accepted in [false, true] {
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                let addr = listener.local_addr().unwrap();
                let trust = if accepted {
                    Ipv4Addr::LOCALHOST
                } else {
                    Ipv4Addr::new(127, 0, 0, 2)
                };
                let task = tokio::spawn(serve_relay(listener, trust.into(), target));
                let mut browser = TcpStream::connect(addr).await.unwrap();
                if accepted {
                    browser.write_all(b"ping").await.unwrap();
                    browser.shutdown().await.unwrap();
                    let (mut host, _) = raw.accept().await.unwrap();
                    let mut payload = Vec::new();
                    host.read_to_end(&mut payload).await.unwrap();
                    assert_eq!(payload, b"ping");
                    host.write_all(b"pong").await.unwrap();
                    host.shutdown().await.unwrap();
                    let mut reply = Vec::new();
                    browser.read_to_end(&mut reply).await.unwrap();
                    assert_eq!(reply, b"pong");
                } else {
                    assert_eq!(browser.read(&mut [0]).await.unwrap(), 0);
                    assert!(
                        timeout(Duration::from_millis(40), raw.accept())
                            .await
                            .is_err()
                    );
                }
                task.abort();
            }
        });
    }
}
