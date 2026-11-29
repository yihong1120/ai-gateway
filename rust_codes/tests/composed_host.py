"""Boot the actual Open WebUI application with the optional Rust host integration."""

import asyncio
from importlib.resources import files
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlparse
from urllib.request import Request as HttpRequest, urlopen
import time
from uuid import uuid4

HERE = Path(__file__).resolve()
WS = HERE.parents[1]
ROOT = WS.parent
BIN = WS / "target/debug"
HOST = WS / "crates/eip-workbench/host"


async def app_test():
    from eip_workbench_host import create_app, private_socket
    from open_webui import functions
    from open_webui.models.auths import Auths
    from open_webui.utils.auth import get_password_hash
    from starlette.requests import Request
    from native_document_runtime import NativeProcessor
    from open_webui.socket import main as sockets
    import psycopg
    from unittest.mock import AsyncMock, patch

    app = create_app()
    assert create_app() is app
    room, mid = str(uuid4()), str(uuid4())
    password = str(uuid4())
    async with app.router.lifespan_context(app):
        try:
            with private_socket():
                raise AssertionError("host socket leased twice")
        except RuntimeError as e:
            assert "in use" in str(e)
        assert app.state.job_service.task is None
        assert type(app.state.workflow.scheduler).__name__ == "NativeScheduler"
        assert (
            type(app.state.workflow.journal).__name__ == "Journal"
            and app.state.workflow.journal._native_calendar_journal
        )
        user = await Auths.insert_new_auth(
            "fixture@example.invalid",
            await get_password_hash(password),
            "fixture",
            role="user",
            oauth={"oidc": {"sub": "fixture"}},
        )
        owner = user.id
        with psycopg.connect(os.environ["DATABASE_URL"]) as db:
            db.execute(
                "INSERT INTO chat(id,user_id,title,chat,created_at,updated_at,archived) VALUES(%s,%s,'roundtrip',%s,1,1,false)",
                (
                    room,
                    owner,
                    json.dumps({"history": {"currentId": mid, "messages": {}}}),
                ),
            )
            db.execute(
                "INSERT INTO chat_message(id,chat_id,user_id,role,content,output,done,status_history,data,created_at,updated_at) VALUES(%s,%s,%s,'assistant',%s,'[]',true,%s,%s,1,1)",
                (
                    f"{room}-{mid}",
                    room,
                    owner,
                    json.dumps("published"),
                    json.dumps([{"description": "已完成", "done": True}]),
                    json.dumps(
                        {
                            "company_agent_job_id": "fixture-job",
                            "company_agent_chat_revision": 2,
                        }
                    ),
                ),
            )
            db.execute("UPDATE chat SET current_message_id=%s WHERE id=%s", (mid, room))
            # The raw WebUI host has never acquired the Agent worker's advisory lease.
            assert db.execute(
                "SELECT pg_try_advisory_xact_lock((('x'||substr(encode(sha256(convert_to('company_agent:worker','UTF8')),'hex'),1,16))::bit(64))::bigint)"
            ).fetchone()[0]

        request = Request({"type": "http", "app": app, "headers": []})
        fid = "official_document_processor"
        stock = (
            files("examples.openwebui.functions")
            .joinpath("official_document_processor_pipe.py")
            .read_text()
        )
        valves = json.dumps({"max_pdf_pages": 47})
        with psycopg.connect(os.environ["DATABASE_URL"]) as db:
            db.execute(
                "INSERT INTO function(id,user_id,name,type,content,meta,valves,is_active,is_global,updated_at,created_at) VALUES (%s,%s,%s,'pipe',%s,'{}',%s,true,false,1,1)",
                (fid, owner, fid, stock, valves),
            )
        pipe = await functions.get_function_module_by_id(request, fid)
        assert isinstance(pipe, NativeProcessor) and pipe.valves.max_pdf_pages == 47
        assert await functions.get_function_module_by_id(request, fid) is pipe
        title = await pipe.pipe(
            {"messages": []}, __user__={"id": owner}, __task__="title_generation"
        )
        assert "title" in title
        with psycopg.connect(os.environ["DATABASE_URL"]) as db:
            db.execute(
                "UPDATE function SET content=%s WHERE id=%s",
                (stock + "\n# local customization", fid),
            )
        custom = await functions.get_function_module_by_id(request, fid)
        assert not isinstance(custom, NativeProcessor)
        with psycopg.connect(os.environ["DATABASE_URL"]) as db:
            db.execute("UPDATE function SET content=%s WHERE id=%s", (stock, fid))
        assert isinstance(
            await functions.get_function_module_by_id(request, fid), NativeProcessor
        )

        async def call(op):
            reader, writer = await asyncio.open_unix_connection(
                os.environ["RUST_EIP_HOST_SOCKET"]
            )
            try:
                writer.write((json.dumps(op) + "\n").encode())
                await writer.drain()
                return json.loads(await reader.readline())
            finally:
                writer.close()
                await writer.wait_closed()

        notify = {
            "operation": "chat_event",
            "owner": owner,
            "chat": room,
            "message": mid,
            "job": "fixture-job",
            "revision": 2,
        }
        emitted = AsyncMock()
        factory = AsyncMock(return_value=emitted)
        with patch.object(sockets, "get_event_emitter", new=factory):
            assert (await call(notify)) == {"value": True}
            assert [a.args[0]["type"] for a in emitted.await_args_list] == [
                "status",
                "chat:completion",
            ]
            assert emitted.await_args.args[0]["data"]["content"] == "published"
            assert (await call(notify | {"revision": 1})) == {
                "value": True
            } and emitted.await_count == 2
            assert "error" in await call(notify | {"owner": "unregistered"})
            factory.assert_awaited_once_with(
                {"user_id": owner, "chat_id": room, "message_id": mid}, update_db=False
            )
    assert not Path(os.environ["RUST_EIP_HOST_SOCKET"]).exists()
    print(
        "Actual Open WebUI lifespan, native scheduler and journal, exclusive external worker, authenticated hydrated Socket.IO notification and cleanup passed.",
        flush=True,
    )

    return password


def launch_group(password):
    from tempfile import NamedTemporaryFile
    from composed_services import service_sections, verify_service_routes

    # Ports are local to this test's separate network namespace.
    config = {
        **os.environ,
        "RUST_WEBUI_PYTHON": sys.executable,
        "RUST_WEBUI_ADAPTER_DIR": str(HOST),
        "RUST_WEBUI_HOST_PORT": "28080",
        "WEBUI_PORT": "18080",
        "WEBUI_URL": "http://127.0.0.1:18080",
        "COMPANY_AGENT_VISIONNAIRE_PORT": "28082",
        "RUST_AGENT_WORKER_METRICS_LISTEN": "127.0.0.1:18094",
    }
    with (
        service_sections(config) as sections,
        NamedTemporaryFile(mode="w", suffix=".toml") as file,
    ):
        for section, values in sections.items():
            file.write(f"[{section}]\n")
            for key, value in values.items():
                if key[0].isupper() and not key.startswith("BWRAP_"):
                    file.write(f"{key} = {json.dumps(value)}\n")
        file.flush()
        cmd = [
            BIN / "ai-gateway",
            "--config",
            file.name,
            "native",
            "run",
            "--company-ai-bridge",
            "host",
            "listener",
            "chat",
            "worker",
            "eip",
            "gateway",
            "identity",
            "agent",
            "management",
            "usage",
            "mcp",
            "mcp-authority",
        ]
        with subprocess.Popen(cmd) as group:
            try:
                deadline = time.monotonic() + 70
                while time.monotonic() < deadline:
                    assert group.poll() is None, (
                        "native service group exited before readiness"
                    )
                    try:
                        with urlopen(
                            "http://127.0.0.1:18080/health", timeout=2
                        ) as response:
                            if response.status == 200:
                                break
                    except (URLError, TimeoutError, ConnectionError):
                        time.sleep(0.1)
                else:
                    raise AssertionError(
                        "WebUI did not become ready through the Rust listener"
                    )
                status_url = "http://127.0.0.1:18080/api/v1/eip/status"
                try:
                    urlopen(status_url, timeout=5)
                except HTTPError as error:
                    assert error.code == 401
                else:
                    raise AssertionError("anonymous workbench returned personal data")
                signin = HttpRequest(
                    "http://127.0.0.1:18080/api/v1/auths/signin",
                    data=json.dumps(
                        {"email": "fixture@example.invalid", "password": password}
                    ).encode(),
                    headers={"content-type": "application/json"},
                )
                with urlopen(signin, timeout=8) as auth:
                    token = json.load(auth)["token"]
                req = HttpRequest(status_url, headers={"Cookie": "token=" + token})
                with urlopen(req, timeout=10) as response:
                    status = json.load(response)
                    assert status["linked"] is False and status["jobs"] == []
                    assert response.headers["cache-control"] == "no-store"
                verify_service_routes(config, group)
                with urlopen("http://127.0.0.1:18094/capacity", timeout=3) as response:
                    assert json.load(response)["company_agent"]["active"] == 0
                print(
                    "Twelve processes launched by the Rust CLI served an actual authenticated browser request through WebUI, the native EIP status handler and its private socket.",
                    flush=True,
                )
            finally:
                group.terminate()
                group.wait(timeout=30)
        assert group.returncode == 0
        assert not Path(config["RUST_EIP_HOST_SOCKET"]).exists()


def main(child=HERE, *, binaries=BIN, hide_sources=False, bound_agent=False, source_mode=None):
    from postgres_fixture import postgres

    with postgres() as dsn, TemporaryDirectory(prefix="webui-host-") as name:
        p = Path(name)
        for directory in ("data", "frontend/static", "static", "private", "cache"):
            (p / directory).mkdir(mode=0o700, parents=True)
        (p / "frontend/index.html").write_text("<html></html>")
        cfg = p / "agent.json"
        cfg.write_text(
            json.dumps(
                {
                    "state_dir": str(p / "data/company_agent"),
                    "orchestration_mode": ("hybrid" if source_mode == "--specialist-agent" else "delegated" if bound_agent or source_mode else "chat"),
                    **({"office_execution_mode": "specialist", "require_delivery_plan": False} if source_mode == "--specialist-agent" else {}),
                }
            )
        )
        env = {
            "PATH": os.environ["PATH"],
            "DATA_DIR": str(p / "data"),
            "DATABASE_URL": dsn,
            "COMPANY_AGENT_DATABASE_URL": dsn,
            "EIP_DATABASE_URL": dsn,
            "EIP_AUTOMATION_KEY_FILE": str(p / "private/eip.key"),
            "COMPANY_AGENT_CONFIG": str(cfg),
            "RUST_EIP_HOST_SOCKET": str(p / "private/events.sock"),
            "RUST_AGENT_PIPE_SOCKET": str(p / "private/pipe.sock"),
            "RUST_EIP_SCHEDULER": "1",
            "RUST_WEBUI_USAGE_FUNCTIONS": "1",
            "RAG_EMBEDDING_MODEL": "",
            "RAG_EMBEDDING_ENGINE": "openai",
            "RUST_AGENT_EXTERNAL_WORKER": "1",
            "RUST_EIP_BIN_DIR": str(binaries),
            "WEBUI_SECRET_KEY": "disposable-secret-for-composed-host",
            "PYTHON_DOTENV_DISABLED": "1",
            "FRONTEND_BUILD_DIR": str(p / "frontend"),
            "STATIC_DIR": str(p / "static"),
            "PYTHONPATH": os.pathsep.join(map(str, (ROOT, HOST))),
            "HF_HUB_OFFLINE": "1",
            "OFFLINE_MODE": "true",
            "FROM_INIT_PY": "true",
            "OPENAI_API_BASE_URLS": "http://127.0.0.1:1/v1",
            "OPENAI_API_KEYS": "offline-fixture",
            "XDG_CACHE_HOME": str(p / "cache"),
            "HF_HOME": str(p / "cache/hf"),
            "TIKTOKEN_CACHE_DIR": str(p / "cache/tokenizer"),
            "ANONYMIZED_TELEMETRY": "False",
        }
        for service in ("agent", "eip"):
            for action in ("upgrade", "init-keys"):
                subprocess.run(
                    [binaries / "workflow-schema", service, action], env=env, check=True
                )
        # Run the real third-party application with a private network namespace.
        # The disposable PG socket remains accessible; no organization or model
        # endpoint can be contacted during application startup.
        socket_dir = Path(parse_qs(urlparse(dsn).query)["host"][0])
        # The stock-host scenario can run with every first-party application source tree hidden.
        masks = []
        if hide_sources:
            for source in (
                ROOT / "company_agent",
                ROOT / "company_mcp",
                ROOT / "examples",
                WS / "crates",
            ):
                masks.extend(["--tmpfs", str(source), "--remount-ro", str(source)])
        if bound_agent:
            # Bind Netask's standard HTTP port without granting the services privileges.
            # The private network has only loopback, with no mapping back to the host.
            python = Path(os.environ.get("BENCH_AGENT_PYTHON", sys.executable))
            from native_bound_jobs import make_nas_certificates
            ca = make_nas_certificates(p / "private")
            paths = (
                "import sys; print(sys.prefix); print(sys.base_prefix); "
                "print(*[p for p in sys.path if p.endswith('site-packages') and not p.startswith(sys.prefix + '/')], sep='\\n')"
            )
            prefixes = subprocess.check_output(
                [python, "-I", "-c", paths],
                text=True,
            ).splitlines()
            cmd = [
                "docker", "run", "--rm", "--pull", "never", "--network", "none",
                "--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
                "--sysctl", "net.ipv4.ip_unprivileged_port_start=0",
                "--add-host", "eip.jiedar.com.tw:127.0.0.1", "--add-host", "api.tavily.com:127.0.0.1",
                "--add-host", "public-web-fixture.example.org:93.184.216.34", "--user", f"{os.getuid()}:{os.getgid()}",
                "--tmpfs", "/tmp:rw,mode=1777", "--workdir", str(p),
                "--mount", f"type=bind,source={ca},target=/etc/ssl/certs/ca-certificates.crt,readonly",
            ]
            for path in dict.fromkeys([Path("/usr"), Path("/etc/ssl"), child.parent, binaries,
                                       *map(Path, filter(None, prefixes)), socket_dir, p]):
                if path == Path("/usr") or not path.is_relative_to("/usr"):
                    cmd.extend(["--mount", f"type=bind,source={path},target={path}" + ("" if path == p else ",readonly")])
            for key in env:
                cmd.extend(["--env", key])
            cmd.extend([os.environ.get("EIP_TEST_PYTHON_IMAGE", "python:3.14-slim"), python, child, "--child", "--bound-agent"])
            subprocess.run(cmd, env=env, check=True, timeout=180)
            return
        cmd = [
            "bwrap",
            "--unshare-net",
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            *masks,
            "--tmpfs",
            "/tmp",
            "--dir",
            socket_dir.parent,
            "--ro-bind",
            socket_dir,
            socket_dir,
            "--bind",
            p,
            p,
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/dev/shm",
            "--chdir",
            p,
            "--",
            os.environ.get("BENCH_AGENT_PYTHON", sys.executable),
            child,
            "--child",
        ]
        if source_mode:
            from native_upload_worker import verify
            verify(binaries, env, [*cmd, source_mode], scenario=source_mode)
        else:
            subprocess.run(cmd, env=env, check=True, timeout=180)


if __name__ == "__main__":
    if "--child" in sys.argv:
        launch_group(asyncio.run(app_test()))
    else:
        main()
