use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};
use tempfile::tempdir;

fn cli(path: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ai-gateway"));
    cmd.current_dir(path)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args(["--config", "config.toml", "native", "--bin-dir", ".", "run"]);
    cmd
}

fn executable(dir: &Path, name: &str, script: &str) {
    let file = dir.join(name);
    fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn listener_and_gateway_receive_separate_credentials() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("config.toml"),
        r#"
[webui]
RUST_WEBUI_HOST_PORT=28080
DATABASE_URL="postgresql+psycopg://local/web"
WEBUI_SECRET_KEY="host-secret"
OPENAI_API_KEYS="host-model-key"
[company_ai_access]
AI_ACCESS_BRIDGE_KEY="synthetic-proof-01234567890123456789"
AI_ACCESS_MASTER_KEY="gateway-admin"
RUST_MODEL_GATEWAY_LISTEN="127.0.0.1:18200"
[litellm]
LITELLM_MASTER_KEY="out-of-scope"
"#,
    )
    .unwrap();
    executable(root, "openwebui-listener", "/usr/bin/env");
    executable(root, "model-gateway", "/usr/bin/env");
    let out = cli(root)
        .env("UNRELATED_PARENT_SECRET", "parent-secret")
        .args([
            "--company-ai-bridge",
            "--ai-proxy-peer",
            "127.0.0.1",
            "listener",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let vars = String::from_utf8(out.stdout).unwrap();
    for expected in [
        "AI_ACCESS_BRIDGE_URL=http://127.0.0.1:18200",
        "RUST_WEBUI_AI_PROXY_PEER=127.0.0.1",
        "DATABASE_URL=postgresql://local/web",
        "AI_ACCESS_BRIDGE_KEY=synthetic-proof-01234567890123456789",
    ] {
        assert!(vars.lines().any(|v| v == expected));
    }
    for absent in [
        "AI_ACCESS_MASTER_KEY",
        "WEBUI_SECRET_KEY",
        "OPENAI_API_KEYS",
        "LITELLM_MASTER_KEY",
        "UNRELATED_PARENT_SECRET",
    ] {
        assert!(!vars.contains(absent));
    }
    let out = cli(root).arg("gateway").output().unwrap();
    assert!(out.status.success());
    let vars = String::from_utf8(out.stdout).unwrap();
    assert!(vars.contains("AI_ACCESS_MASTER_KEY=gateway-admin"));
    assert!(!vars.contains("DATABASE_URL=") && !vars.contains("WEBUI_SECRET_KEY"));
}

#[test]
fn rejects_conflicting_proofs_and_overlapping_ports_before_starting_children() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    executable(root, "openwebui-listener", "touch started");
    executable(root, "model-gateway", "touch started");
    for (second, listen) in [
        (
            "another-synthetic-proof-with-32-characters",
            "127.0.0.1:18013",
        ),
        (
            "matching-synthetic-proof-with-32-characters",
            "127.0.0.1:28080",
        ),
    ] {
        fs::write(
            root.join("config.toml"),
            format!(
                r#"
[webui]
RUST_WEBUI_HOST_PORT=28080
AI_ACCESS_BRIDGE_KEY="matching-synthetic-proof-with-32-characters"
[company_ai_access]
AI_ACCESS_BRIDGE_KEY="{second}"
RUST_MODEL_GATEWAY_LISTEN="{listen}"
"#
            ),
        )
        .unwrap();
        let out = cli(root)
            .args(["--company-ai-bridge", "listener", "gateway"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(!root.join("started").exists());
        assert!(!String::from_utf8_lossy(&out.stderr).contains(second));
    }
}

#[test]
fn worker_and_identity_only_receive_applicable_host_credentials() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join("config.toml"),
        r#"
[webui]
DATABASE_URL="postgres://local/web"
WEBUI_URL="https://fixture.invalid"
WEBUI_SECRET_KEY="identity-only"
OAUTH_CLIENT_SECRET="authn"
AI_ACCESS_BRIDGE_KEY="bridge-only"
COMPANY_MCP_BACKEND_KEY="mcp-only"
OPENAI_API_KEYS="worker-model-key"
LITELLM_USAGE_READER_KEY="usage-only"
"#,
    )
    .unwrap();
    executable(root, "company-agent-worker", "/usr/bin/env");
    executable(root, "webui-identity", "/usr/bin/env");
    let worker = cli(root).arg("worker").output().unwrap();
    assert!(worker.status.success());
    let vars = String::from_utf8(worker.stdout).unwrap();
    assert!(
        vars.contains("COMPANY_AGENT_DATABASE_URL=postgres://local/web")
            && vars.contains("OPENAI_API_KEYS=worker-model-key")
    );
    for key in [
        "WEBUI_SECRET_KEY",
        "OAUTH_CLIENT_SECRET",
        "LITELLM_USAGE_READER_KEY",
        "AI_ACCESS_BRIDGE_KEY",
        "COMPANY_MCP_BACKEND_KEY",
    ] {
        assert!(!vars.contains(key));
    }
    let identity = cli(root).arg("identity").output().unwrap();
    assert!(identity.status.success());
    let vars = String::from_utf8(identity.stdout).unwrap();
    assert!(
        vars.contains("OAUTH_CLIENT_SECRET=authn")
            && vars.contains("WEBUI_SECRET_KEY=identity-only")
    );
    for key in [
        "OPENAI_API_KEYS",
        "AI_ACCESS_BRIDGE_KEY",
        "COMPANY_MCP_BACKEND_KEY",
    ] {
        assert!(!vars.contains(key));
    }
}

#[test]
fn private_socket_and_worker_mode_reach_the_consuming_services() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("config.toml"), "[webui]\n").unwrap();
    executable(root, "visionnaire-chat", "/usr/bin/env");
    executable(root, "company-agent-worker", "echo \"$1\"; /usr/bin/env");
    executable(root, "eip-workbench", "/usr/bin/env");
    for (service, expected) in [
        ("chat", vec!["RUST_AGENT_PIPE_SOCKET=/private/pipe"]),
        (
            "worker",
            vec![
                "--native-only",
                "RUST_AGENT_WEBUI_EVENT_SOCKET=/private/events",
                "RUST_EIP_HOST_SOCKET=/private/eip",
            ],
        ),
        ("eip", vec!["RUST_EIP_HOST_SOCKET=/private/eip"]),
    ] {
        let mut cmd = cli(root);
        cmd.env("RUST_AGENT_PIPE_SOCKET", "/private/pipe")
            .env("RUST_AGENT_WEBUI_EVENT_SOCKET", "/private/events")
            .env("RUST_EIP_HOST_SOCKET", "/private/eip");
        if service == "worker" {
            cmd.arg("--native-only-worker");
        }
        let out = cmd.arg(service).output().unwrap();
        assert!(out.status.success());
        let values = String::from_utf8(out.stdout).unwrap();
        for item in expected {
            assert!(values.lines().any(|x| x == item));
        }
    }
}

#[test]
fn terminates_siblings_if_a_member_fails() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("config.toml"), "[identity]\n[ai_usage]\n").unwrap();
    executable(
        root,
        "management-api",
        "echo $$ > healthy.pid; exec /bin/sleep 30",
    );
    executable(
        root,
        "ai-usage",
        "while [ ! -s healthy.pid ]; do /bin/sleep .01; done; exit 1",
    );
    let out = cli(root).args(["management", "usage"]).output().unwrap();
    assert!(!out.status.success());
    let pid: i32 = fs::read_to_string(root.join("healthy.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[test]
fn chat_receives_only_selected_storage_provider_credentials() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("config.toml"), "[webui]\nSTORAGE_PROVIDER='s3'\n").unwrap();
    executable(root, "visionnaire-chat", "/usr/bin/env");
    let out = cli(root)
        .env("AWS_SECRET_ACCESS_KEY", "s3-fixture")
        .env("AZURE_STORAGE_KEY", "other-store")
        .env("AZURE_AI_API_KEY", "model-provider")
        .env("GOOGLE_API_KEY", "model-provider")
        .env("GOOGLE_APPLICATION_CREDENTIALS", "other-store")
        .arg("chat")
        .output()
        .unwrap();
    assert!(out.status.success());
    let vars = String::from_utf8(out.stdout).unwrap();
    assert!(vars.contains("AWS_SECRET_ACCESS_KEY=s3-fixture"));
    assert!(!vars.contains("other-store") && !vars.contains("model-provider"));
}

#[test]
fn external_webui_uses_its_original_host_settings_and_private_port() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let python = root.join("webui-python");
    fs::write(root.join("serve_host.py"), "").unwrap();
    executable(root, "webui-python", "echo \"$@\"; /usr/bin/env");
    let config = format!(
        "[webui]\nRUST_WEBUI_PYTHON={:?}\nRUST_WEBUI_ADAPTER_DIR={:?}\nRUST_EIP_HOST_SOCKET='/private/events'\nRUST_WEBUI_HOST_PORT=28081\nWEBUI_SECRET_KEY='original-session-key'\n[litellm]\nLITELLM_MASTER_KEY='unrelated'\n",
        python, root
    );
    fs::write(root.join("config.toml"), config).unwrap();
    let out = cli(root)
        .env("UNRELATED_PRIVATE", "canary")
        .arg("host")
        .output()
        .unwrap();
    assert!(out.status.success());
    let fields = String::from_utf8(out.stdout).unwrap();
    for expected in [
        "-m serve_host",
        "RUST_WEBUI_HOST_PORT=28081",
        "RUST_EIP_SCHEDULER=1",
        "WEBUI_SECRET_KEY=original-session-key",
        "RUST_EIP_HOST_SOCKET=/private/events",
    ] {
        assert!(fields.lines().any(|line| line == expected));
    }
    assert!(!fields.contains("UNRELATED_PRIVATE") && !fields.contains("LITELLM_MASTER_KEY"));
    // The two processes must be configured to communicate when started together.
    assert!(!cli(root).args(["host", "chat"]).status().unwrap().success());
}

#[test]
fn host_drains_its_own_worker_before_its_process_group_exits() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("config.toml"), "[identity]\n[ai_usage]\n").unwrap();
    executable(
        root,
        "subworker",
        "trap 'echo lost-lease > wrong-order; exit 1' TERM; echo ready > subworker-ready; while [ ! -f permit-release ]; do /bin/sleep .05; done",
    );
    executable(
        root,
        "management-api",
        "./subworker & task=$!; trap 'echo drain > permit-release; wait $task; exit 0' TERM; wait $task",
    );
    executable(
        root,
        "ai-usage",
        "while [ ! -s subworker-ready ]; do /bin/sleep .05; done; exit 1",
    );
    let result = cli(root).args(["management", "usage"]).output().unwrap();
    assert!(!result.status.success());
    assert!(root.join("permit-release").exists());
    assert!(!root.join("wrong-order").exists());
}

#[test]
fn encrypted_valves_and_external_tools_get_their_own_worker_settings() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    executable(dir, "company-agent-worker", "/usr/bin/env");
    let policy = dir.join("policy.json");
    for (external, valves) in [(false, true), (true, false), (false, false)] {
        let servers = if external {
            r#"[{"id":"fixture"}]"#
        } else {
            "[]"
        };
        fs::write(&policy, format!(r#"{{"mcp_servers":{servers}}}"#)).unwrap();
        fs::write(dir.join("config.toml"), format!("[webui]\nCOMPANY_AGENT_CONFIG={policy:?}\nENABLE_VALVE_ENCRYPTION='{valves}'\nWEBUI_SECRET_KEY='function-key'\nOAUTH_CLIENT_SECRET='login-client'\nOAUTH_SESSION_TOKEN_ENCRYPTION_KEY='session-key'\n")).unwrap();
        let vars = cli(dir).arg("worker").output().unwrap();
        assert!(vars.status.success());
        let vars = String::from_utf8(vars.stdout).unwrap();
        assert_eq!(
            vars.contains("WEBUI_SECRET_KEY=function-key"),
            external || valves
        );
        assert_eq!(vars.contains("OAUTH_CLIENT_SECRET=login-client"), external);
        assert_eq!(
            vars.contains("OAUTH_SESSION_TOKEN_ENCRYPTION_KEY=session-key"),
            external
        );
        for mode in ["--native-only-worker", "--rust-only"] {
            let native = cli(dir).args([mode, "worker"]).output().unwrap();
            assert!(native.status.success());
            let native = String::from_utf8(native.stdout).unwrap();
            assert_eq!(native.contains("WEBUI_SECRET_KEY=function-key"), valves);
            assert_eq!(
                native.contains("OAUTH_CLIENT_SECRET=login-client"),
                external
            );
            assert_eq!(
                native.contains("OAUTH_SESSION_TOKEN_ENCRYPTION_KEY=session-key"),
                external
            );
        }
    }
}
