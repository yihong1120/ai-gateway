"""Exercise the real DEV units, OAuth callback, snapshot checks and listener inside a private network."""

from contextlib import contextmanager, ExitStack
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

HERE = Path(__file__).resolve()
ROOT = HERE.parents[4]
BIN = ROOT / "rust_codes/target/debug"
HOST = ROOT / "rust_codes/crates/eip-workbench/host"
ORIGIN = "https://ai-dev.changdar-server.mooo.com"
ISSUER = "https://changdar-server.mooo.com/keycloak/realms/visionnaire"
LLM = "http://127.0.0.1:14002"
WEB_DSN = "postgresql://openwebui_dev@127.0.0.1:15432/openwebui_dev"


def save(path, values):
    path.write_text(json.dumps(values))
    path.chmod(0o600)


def cli(*args, **options):
    return subprocess.run([BIN / "ai-gateway", "native", "dev", *args], **options)


@contextmanager
def start(service):
    with subprocess.Popen(
        [BIN / "ai-gateway", "native", "dev", service], cwd=ROOT
    ) as process:
        try:
            yield process
        finally:
            process.terminate()
            process.wait(28)


def call(path, method="GET", port=18082, headers=None):
    try:
        response = urlopen(
            Request(
                f"http://127.0.0.1:{port}" + path, method=method, headers=headers or {}
            ),
            timeout=5,
        )
    except HTTPError as exc:
        response = exc
    with response:
        return response.status, response.headers, response.read()


def ready(process, port, path):
    deadline = time.monotonic() + 75
    while time.monotonic() < deadline:
        assert process.poll() is None, process.returncode
        try:
            status, _, _ = call(path, port=port)
            if status < 500:
                return
        except (URLError, TimeoutError, ConnectionError):
            pass
        time.sleep(0.15)
    raise AssertionError((port, path))


def roles(web, cfg):
    import unittest
    from unittest.mock import patch
    from examples.deployment.dev.test_oauth_callback import OAuthCallbackTests
    from eip_workbench_host import create_dev_app
    from examples.deployment.dev.app import dev_role

    os.environ.update(
        web,
        RUST_EIP_HOST_SOCKET=str(cfg / "native-eip.sock"),
        RUST_EIP_BIN_DIR=str(BIN),
        RUST_EIP_SCHEDULER="1",
    )
    app = create_dev_app()
    hook = app.state.oauth_manager.get_user_role
    assert hook is not dev_role
    from fastapi import HTTPException
    import asyncio

    async def decision(callback, roles, claims):
        try:
            return await callback(
                None, {"dev_roles": roles}, token_claims={"dev_roles": claims}
            )
        except HTTPException as denied:
            return denied.status_code, denied.detail

    for raw in (
        None,
        [],
        "dev-admin",
        ["user"],
        ["dev-user"],
        ["dev-admin", "dev-user"],
        ["dev-user", 1],
        {"roles": ["dev-admin"]},
    ):
        for fallback in (None, ["dev-admin"], []):
            assert asyncio.run(decision(hook, raw, fallback)) == asyncio.run(
                decision(dev_role, raw, fallback)
            )

    class NativeCallback(OAuthCallbackTests):
        @classmethod
        def setUpClass(cls):
            # The isolated launcher already validated and projected the snapshot.
            with patch("examples.deployment.dev.test_oauth_callback.load_environment"):
                super().setUpClass()
            cls.dev_role = staticmethod(hook)

    result = unittest.TextTestRunner().run(
        unittest.defaultTestLoader.loadTestsFromTestCase(NativeCallback)
    )
    assert result.wasSuccessful() and result.testsRun == 6


def profile():
    import psycopg

    home = Path.home()
    cfg = home / ".config/ai-gateway-dev"
    data = home / ".local/share/ai-gateway-dev"
    cfg.mkdir(parents=True, mode=0o700)
    for p in [
        data / "webui",
        home / "static",
        home / "frontend/static",
        home / "cache",
    ]:
        p.mkdir(parents=True, mode=0o700)
    (home / "frontend/index.html").write_text("<html></html>")
    tools = home / "venv/bin"
    tools.mkdir(parents=True)
    # External LiteLLM entry is only used for CLI/config contract assertions.
    llm_tool = tools / "litellm"
    llm_tool.write_text(
        '#!/bin/sh\ntest "$*" = "--config litellm.yaml --host 127.0.0.1 --port 14002" && test "$DATABASE_URL" = "$LITELLM_DATABASE_URL"\n'
    )
    llm_tool.chmod(0o700)
    venv_path = str(tools) + os.pathsep + os.environ["PATH"]
    llm_dsn = WEB_DSN.replace("openwebui_dev", "litellm_dev")
    llm = {"DATABASE_URL": llm_dsn, "LITELLM_DATABASE_URL": llm_dsn, "PATH": venv_path}
    (cfg / "litellm.yaml").write_text("model_list: []")
    web = {
        "DATABASE_URL": WEB_DSN,
        "EIP_DATABASE_URL": WEB_DSN,
        "COMPANY_AGENT_DATABASE_URL": WEB_DSN,
        "DATA_DIR": str(data / "webui"),
        "WEBUI_URL": ORIGIN,
        "OAUTH_CLIENT_ID": "open-webui-dev",
        "OPENID_PROVIDER_URL": ISSUER + "/.well-known/openid-configuration",
        "OPENID_REDIRECT_URI": ORIGIN + "/oauth/oidc/callback",
        "ENABLE_LOGIN_FORM": "false",
        "OAUTH_ROLES_CLAIM": "dev_roles",
        "OAUTH_ALLOWED_ROLES": "dev-user,dev-admin",
        "OAUTH_ADMIN_ROLES": "dev-admin",
        "ENABLE_OAUTH_ROLE_MANAGEMENT": "true",
        "ENABLE_PASSWORD_AUTH": "false",
        "ENABLE_SIGNUP": "false",
        "ENABLE_PERSISTENT_CONFIG": "false",
        "OPENAI_API_BASE_URLS": LLM + "/v1",
        "OFFICIAL_DOCUMENT_LITELLM_BASE_URL": LLM + "/v1",
        "LITELLM_USAGE_BASE_URL": LLM,
        "OPENAI_API_KEYS": "disposable",
        "WEBUI_SECRET_KEY": "long-disposable-dev-session-test-secret",
        "COMPANY_AGENT_CONFIG": str(cfg / "company.json"),
        "EIP_AUTOMATION_KEY_FILE": str(cfg / "eip-automation.key"),
        "FRONTEND_BUILD_DIR": str(home / "frontend"),
        "STATIC_DIR": str(home / "static"),
        "RAG_EMBEDDING_MODEL": "",
        "RAG_EMBEDDING_ENGINE": "openai",
        "OFFLINE_MODE": "true",
        "HF_HUB_OFFLINE": "1",
        "FROM_INIT_PY": "true",
        "XDG_CACHE_HOME": str(home / "cache"),
        "PATH": str(Path(sys.executable).parent) + os.pathsep + os.environ["PATH"],
        "ENABLE_OAUTH_PERSISTENT_CONFIG": "false",
        "AI_ACCESS_ENABLED": "true",
        "AI_ACCESS_BRIDGE_URL": "http://127.0.0.1:18083",
        "AI_ACCESS_BRIDGE_KEY": "x" * 48,
    }
    save(
        cfg / "company.json",
        {"state_dir": str(data / "company_agent"), "orchestration_mode": "chat"},
    )
    access = {
        "AI_ACCESS_DATABASE_URL": WEB_DSN,
        "AI_ACCESS_DB_SCHEMA": "company_ai_access_dev",
        "AI_ACCESS_ENVIRONMENT": "dev",
        "AI_ACCESS_STATE_DIR": str(data / "company-ai-access"),
        "AI_ACCESS_LITELLM_URL": LLM,
        "AI_ACCESS_ORIGIN": ORIGIN,
        "AI_ACCESS_MODELS": "example",
        "AI_ACCESS_MASTER_KEY": "test-upstream",
        "AI_ACCESS_INFERENCE_CIDRS": "127.0.0.1/32",
        "AI_ACCESS_ISSUER": ISSUER,
        "AI_ACCESS_DIRECTORY_CLIENT": "company-ai-access-dev-directory",
        "AI_ACCESS_DIRECTORY_SECRET": "synthetic-directory",
        "AI_ACCESS_ROLE_CLIENT_UUID": "synthetic-role-client",
        "AI_ACCESS_REQUIRED_ROLES": "dev-user,dev-admin",
        "AI_ACCESS_ADMIN_ROLES": "dev-admin",
        "AI_ACCESS_BRIDGE_KEY": "x" * 48,
    }
    for service, values, bad in [
        (
            "webui",
            web,
            {
                "EIP_DATABASE_URL": llm_dsn,
                "DATA_DIR": "/tmp/production",
                "OAUTH_ALLOWED_ROLES": "admin",
                "AI_ACCESS_BRIDGE_URL": "http://127.0.0.1:18013",
                "DATABASE_URL": WEB_DSN + "?host=/tmp/wrong",
            },
        ),
        (
            "ai-access",
            access,
            {
                "AI_ACCESS_DB_SCHEMA": "company_ai_access",
                "AI_ACCESS_LITELLM_URL": "http://127.0.0.1:4000",
                "AI_ACCESS_REQUIRED_ROLES": "user",
            },
        ),
        ("litellm", llm, {"LITELLM_DATABASE_URL": WEB_DSN, "DATABASE_URL": WEB_DSN}),
    ]:
        path = cfg / (service + ".json")
        for key, val in bad.items():
            save(path, values | {key: val})
            assert cli(service, "--check", capture_output=True).returncode == 2, (
                service,
                key,
            )
        save(path, values)
        path.chmod(0o644)
        assert cli(service, "--check", capture_output=True).returncode == 2
        path.chmod(0o600)
        cli(
            service,
            "--check",
            check=True,
            cwd=ROOT,
            env=os.environ | {"DATABASE_URL": "postgresql://unrelated.invalid/wrong"},
        )
    assert (
        subprocess.run(
            [
                BIN / "openwebui-listener",
                "--dev-site",
                "--browser-port",
                "18082",
                "--host-port",
                "28084",
                "--agent-base",
                "http://127.0.0.1:18091",
            ],
            capture_output=True,
            timeout=5,
        ).returncode
        != 0
    )
    wrong_entry = cfg / "generic.toml"
    wrong_entry.write_text(
        f'[webui]\nWEBUI_URL="{ORIGIN}"\nRUST_WEBUI_HOST_PORT="28084"\n[company_ai_access]\nAI_ACCESS_ORIGIN="{ORIGIN}"\n'
    )
    for service in ("host", "listener", "identity", "gateway"):
        result = subprocess.run(
            [BIN / "ai-gateway", "--config", wrong_entry, "native", "run", service],
            capture_output=True,
        )
        assert result.returncode == 2 and b"Use native dev" in result.stderr
    company = cfg / "company.json"
    original = json.loads(company.read_text())
    save(company, original | {"state_dir": "/tmp/shared-state"})
    assert cli("webui", "--check", capture_output=True).returncode == 2
    save(company, original)
    cli("litellm", check=True)
    cli("relay", "--check", check=True)
    for service in ("agent", "eip"):
        for action in ("upgrade", "init-keys"):
            subprocess.run(
                [BIN / "workflow-schema", service, action],
                env=os.environ | web,
                check=True,
            )
    with ExitStack() as stack:
        gateway = stack.enter_context(start("ai-access"))
        ready(gateway, 18083, "/v1/models")
        browser = stack.enter_context(start("webui"))
        ready(browser, 18082, "/health")
        status, h, b = call("/health")
        assert (
            status == 200 and h["x-ai-environment"] == "dev" and json.loads(b)["status"]
        )
        for path in [
            "/connections/identity",
            "/connections/users",
            "/api/v1/auths/update/password",
            "/api/v1/auths/add",
            "/api/v1/users/someone/update",
            "/api/v1/users/someone",
        ]:
            for method in ("GET", "POST", "DELETE"):
                status, h, b = call(path, method)
                assert (status, h["x-ai-environment"], json.loads(b)["detail"]) == (
                    403,
                    "dev",
                    "DEV does not manage shared Keycloak accounts.",
                )
        assert call("/api/visionnaire/chat")[0] == 404
        assert call("/company-ai/setup")[0] == 403
        status, h, _ = call(
            "/company-ai/setup", headers={"X-Forwarded-For": "127.0.0.1"}
        )
        assert status == 200 and h["x-ai-environment"] == "dev", (status, h)
        assert call("/connections/identity", port=28084)[0] == 403
        with psycopg.connect(WEB_DSN) as db:
            assert db.execute(
                "select to_regclass('company_ai_access_dev.registry_metadata') is not null"
            ).fetchone()[0]
        assert (data / "webui/company_agent/checkpoint.key").stat().st_size == 32
    assert not (cfg / "native-eip.sock").exists()
    roles(web, cfg)
    print(
        "Isolated Rust DEV entry, gateway, 18 identity denials, response markers and 6 installed OAuth callbacks passed."
    )


def child():
    bindir = Path(subprocess.check_output(["pg_config", "--bindir"], text=True).strip())
    db = Path.home() / "db"
    subprocess.run(
        [
            bindir / "initdb",
            "-D",
            db,
            "-U",
            "openwebui_dev",
            "-A",
            "trust",
            "--no-locale",
            "--encoding=UTF8",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    subprocess.run(
        [
            bindir / "pg_ctl",
            "-D",
            db,
            "-l",
            Path.home() / "pg.log",
            "-o",
            "-h 127.0.0.1 -k /tmp -p 15432",
            "-w",
            "start",
        ],
        check=True,
    )
    try:
        subprocess.run(
            [
                bindir / "createdb",
                "-h",
                "127.0.0.1",
                "-p",
                "15432",
                "-U",
                "openwebui_dev",
                "openwebui_dev",
            ],
            check=True,
        )
        profile()
    finally:
        subprocess.run(
            [bindir / "pg_ctl", "-D", db, "-m", "immediate", "stop"], check=True
        )


if __name__ == "__main__":
    if "--child" in sys.argv:
        child()
    else:
        with tempfile.TemporaryDirectory(prefix="native-dev-") as d:
            env = {
                "HOME": d,
                "PATH": os.environ["PATH"],
                "PYTHONPATH": os.pathsep.join(map(str, [ROOT, HOST])),
                "PYTHONDONTWRITEBYTECODE": "1",
                "LANG": "C.UTF-8",
            }
            executable = os.environ.get("BENCH_AGENT_PYTHON", sys.executable)
            subprocess.run(
                [
                    "bwrap",
                    "--unshare-net",
                    "--die-with-parent",
                    "--ro-bind",
                    "/",
                    "/",
                    "--tmpfs",
                    "/tmp",
                    "--bind",
                    d,
                    d,
                    "--dev",
                    "/dev",
                    "--proc",
                    "/proc",
                    "--tmpfs",
                    "/dev/shm",
                    "--chdir",
                    ROOT,
                    "--",
                    executable,
                    HERE,
                    "--child",
                ],
                env=env,
                check=True,
                timeout=175,
            )
