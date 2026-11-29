"""Run the loopback browser listener, a WebUI session authority and a network-guarded Company AI gateway."""

import contextlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
import psycopg


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, status, body, mime="application/json", headers=()):
        if not isinstance(body, bytes):
            body = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        for key, value in headers:
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(body)


class Host(Handler):
    calls = []

    def do_GET(self):
        self.calls.append(self.path)
        assert self.path == "/api/v1/auths/"
        assert (
            self.headers.get("x-company-ai-bridge") is None
            and self.headers.get("x-company-ai-subject") is None
        )
        session = self.headers.get("cookie", "").removeprefix("token=")
        who = {"browser-a": "alice", "browser-b": "bob", "pending": "pending"}.get(
            session
        )
        if self.headers.get("authorization") == "Bearer human-session":
            who = "alice"
        if not who:
            return self.reply(401, {})
        self.reply(
            200,
            {
                "id": who,
                "role": {"alice": "user", "bob": "admin", "pending": "pending"}[who],
                "oauth": {"oidc": {"sub": "untrusted-session-data"}},
                "token": "private-webui-cookie",
            },
            headers=[("Set-Cookie", "should-not-leak=1")],
        )


class Gateway(Handler):
    key = "synthetic-bridge-key-only-for-contract-tests"
    calls = []
    resume = threading.Event()
    broken = False

    def do_GET(self):
        self.handle_api()

    def do_POST(self):
        self.handle_api()

    def handle_api(self):
        h = {k.lower(): v for k, v in self.headers.items()}
        assert h["x-company-ai-bridge"] == self.key and "cookie" not in h
        assert (
            "x-forwarded-for" not in h
            and "forwarded" not in h
            and "x-company-ai-network-proxy" not in h
        )
        body = self.rfile.read(int(h.get("content-length") or 0))
        self.calls.append((self.path, h, body))
        if self.path == "/company-ai/network-access":
            ok = h["x-company-ai-client-ip"] in ("192.0.2.44", "127.0.0.1")
            return self.reply(
                200 if ok else 403, {"allowed": True} if ok and not self.broken else {}
            )
        if self.path.endswith("/chat/completions"):
            self.send_response(200)
            self.send_header("content-type", "text/event-stream")
            self.send_header("x-company-ai-bridge", "should-never-leak")
            self.send_header("set-cookie", "upstream=private")
            self.end_headers()
            self.wfile.write(b"data: first\n\n")
            self.wfile.flush()
            assert self.resume.wait(6)
            self.wfile.write(b"data: second\n\n")
            return
        self.reply(
            202,
            {"ok": True},
            headers=[
                ("Retry-After", "9"),
                ("Set-Cookie", "private=1"),
                ("X-Company-AI-Subject", "private"),
            ],
        )


@contextlib.contextmanager
def serve(handler):
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as srv:
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            yield srv.server_port
        finally:
            srv.shutdown()


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def write_config(path, web, gateway):
    def table(name, values):
        return (
            "["
            + name
            + "]\n"
            + "".join(f"{k} = {json.dumps(v)}\n" for k, v in values.items())
        )

    path.write_text(table("webui", web) + table("company_ai_access", gateway))
    path.chmod(0o600)


def launch_command(launcher, cfg_file, binary):
    return [launcher, "--config", cfg_file, "native", "--bin-dir", binary.parent]


def native_group(launcher, binary, root, db, web):
    public, api = port(), port()
    config = root / "native-group.toml"
    registry = root / "registry"
    registry.mkdir(mode=0o700)
    web = dict(
        web,
        WEBUI_PORT=str(public),
        AI_ACCESS_BRIDGE_URL="http://127.0.0.1:1",
        DATA_DIR=str(root / "agent-data"),
        EIP_AUTOMATION_KEY_FILE=str(root / "keys/eip.key"),
    )
    # Only the gateway section stores the shared proof. The launcher projects it to the listener.
    proof = web.pop("AI_ACCESS_BRIDGE_KEY")
    gateway = {
        "AI_ACCESS_DATABASE_URL": web["DATABASE_URL"],
        "AI_ACCESS_DB_SCHEMA": "company_ai_access_launcher",
        "AI_ACCESS_ORIGIN": "https://fixture.invalid",
        "AI_ACCESS_STATE_DIR": str(registry),
        "AI_ACCESS_ENVIRONMENT": "test",
        "AI_ACCESS_LITELLM_URL": "http://127.0.0.1:1",
        "AI_ACCESS_MASTER_KEY": "fixture",
        "AI_ACCESS_MODELS": "fixture-model",
        "AI_ACCESS_INFERENCE_CIDRS": "192.0.2.44/32",
        "AI_ACCESS_ISSUER": "https://127.0.0.1:1/realms/test",
        "AI_ACCESS_REQUIRED_ROLES": "staff",
        "AI_ACCESS_ROLE_CLIENT_UUID": "fixture",
        "AI_ACCESS_DIRECTORY_CLIENT": "fixture",
        "AI_ACCESS_DIRECTORY_SECRET": "fixture",
        "AI_ACCESS_BRIDGE_KEY": proof,
        "RUST_MODEL_GATEWAY_LISTEN": f"127.0.0.1:{api}",
    }
    write_config(config, web, gateway)
    env = {"PATH": os.environ["PATH"], "HOME": str(root)}
    cli = launch_command(launcher, config, binary)

    def setup(*args):
        return subprocess.run([*cli, "setup", *args], env=env, capture_output=True)

    assert setup("agent").returncode != 0
    assert db.execute("SELECT to_regnamespace('company_agent') IS NULL").fetchone() == (
        True,
    )
    assert setup("--apply", "agent", "eip").returncode == 0
    keys = [
        root / "agent-data/company_agent/checkpoint.key",
        root / "agent-data/company_agent/nas.key",
        root / "keys/eip.key",
    ]
    keydata = [k.read_bytes() for k in keys]
    assert [len(v) for v in keydata] == [32, 32, 44] and all(
        k.stat().st_mode & 0o777 == 0o600 for k in keys
    )
    assert (
        setup("agent", "eip").returncode == 0
        and setup("--apply", "agent", "eip").returncode == 0
    )
    assert [k.read_bytes() for k in keys] == keydata
    assert db.execute(
        "SELECT to_regclass('eip.accounts') IS NOT NULL AND to_regclass('company_agent.web_jobs') IS NOT NULL"
    ).fetchone() == (True,)
    proc = subprocess.Popen(
        [
            *cli,
            "run",
            "--company-ai-bridge",
            "--ai-proxy-peer",
            "127.0.0.1",
            "listener",
            "gateway",
        ],
        env=env,
        stdout=subprocess.DEVNULL,
    )
    try:

        def get(peer):
            req = urllib.request.Request(
                f"http://127.0.0.1:{public}/company-ai/network-access",
                headers={"X-Forwarded-For": peer},
            )
            try:
                with urllib.request.urlopen(req, timeout=2) as res:
                    return res.status, json.load(res)
            except urllib.error.HTTPError as ex:
                return ex.code, json.load(ex)

        for _ in range(150):
            if proc.poll() is not None:
                raise RuntimeError("native service group exited")
            try:
                if get("192.0.2.44") == (200, {"allowed": True}):
                    break
            except (OSError, ValueError):
                pass
            time.sleep(0.04)
        else:
            raise AssertionError("native gateway/listener group did not become ready")
        assert get("192.0.2.44, 203.0.113.56")[0] == 403
    finally:
        proc.terminate()
        assert proc.wait(25) == 0
    for endpoint in (public, api):
        with socket.socket() as probe:
            assert probe.connect_ex(("127.0.0.1", endpoint)) != 0
    print(
        "Native launcher verified with two real service processes, scoped proof, PostgreSQL schema/key setup and group shutdown"
    )


def run(binary, launcher=None):
    bindir = Path(subprocess.check_output(["pg_config", "--bindir"], text=True).strip())
    with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
        root = Path(tmp)
        (root / "sock").mkdir()
        subprocess.run(
            [
                bindir / "initdb",
                "-D",
                root / "db",
                "-U",
                "fixture",
                "--auth-local=trust",
                "--auth-host=reject",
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
                root / "db",
                "-l",
                root / "pg.log",
                "-o",
                f"-c listen_addresses='' -k {root / 'sock'} -p 15432",
                "-w",
                "start",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        stack.callback(
            subprocess.run,
            [bindir / "pg_ctl", "-D", root / "db", "-m", "immediate", "stop"],
            stdout=subprocess.DEVNULL,
        )
        dsn = f"postgresql://fixture@localhost:15432/postgres?host={root / 'sock'}"
        db = stack.enter_context(psycopg.connect(dsn, autocommit=True))
        db.execute('CREATE TABLE "user"(id text PRIMARY KEY,role text,oauth jsonb)')
        for who, role in [("alice", "user"), ("bob", "admin"), ("pending", "pending")]:
            db.execute(
                'INSERT INTO "user" VALUES (%s,%s,%s)',
                (who, role, json.dumps({"oidc": {"sub": "subject-" + who}})),
            )
        host = stack.enter_context(serve(Host))
        gateway = stack.enter_context(serve(Gateway))
        flutter = root / "flutter"
        flutter.mkdir()
        (flutter / "index.html").write_text("company app")
        (flutter / "outside.js").symlink_to(root / "pg.log")
        cfg = {
            "PATH": os.environ["PATH"],
            "HOME": tmp,
            "AI_ACCESS_ENABLED": "true",
            "DATABASE_URL": dsn,
            "AI_ACCESS_BRIDGE_URL": f"http://127.0.0.1:{gateway}",
            "AI_ACCESS_BRIDGE_KEY": Gateway.key,
            "AI_ACCESS_FLUTTER_DIR": str(flutter),
            "RUST_WEBUI_HOST_PORT": str(host),
        }
        for mode in ("proxy", "direct", "disabled"):
            public, private = port(), port()
            env = {
                **cfg,
                "WEBUI_PORT": str(public),
                "COMPANY_AGENT_VISIONNAIRE_PORT": str(private),
            }
            if mode == "proxy":
                env["RUST_WEBUI_AI_PROXY_PEER"] = "127.0.0.1"
            if mode == "disabled":
                env.pop("AI_ACCESS_ENABLED")
            command = [binary]
            if mode == "proxy" and launcher:
                config = root / "native-listener.toml"
                shell = {k: env.pop(k) for k in ("PATH", "HOME")}
                env.pop("RUST_WEBUI_AI_PROXY_PEER")
                env.pop("AI_ACCESS_ENABLED")
                proof = env.pop("AI_ACCESS_BRIDGE_KEY")
                write_config(config, env, {"AI_ACCESS_BRIDGE_KEY": proof})
                command = launch_command(launcher, config, binary) + [
                    "run",
                    "--company-ai-bridge",
                    "--ai-proxy-peer",
                    "127.0.0.1",
                    "listener",
                ]
                env = shell
            proc = subprocess.Popen(command, env=env, stdout=subprocess.DEVNULL)
            try:
                for _ in range(150):
                    if proc.poll() is not None:
                        raise RuntimeError("listener did not start")
                    try:
                        with socket.create_connection(
                            ("127.0.0.1", public), timeout=0.1
                        ):
                            break
                    except OSError:
                        time.sleep(0.02)

                def open_request(
                    path,
                    method="GET",
                    data=None,
                    h=None,
                    *,
                    ingress=True,
                    private_socket=False,
                ):
                    headers = (
                        {"X-Forwarded-For": "198.51.100.66, 192.0.2.44"}
                        if mode == "proxy" and ingress
                        else {}
                    )
                    headers.update(h or {})
                    if data is not None and not isinstance(data, bytes):
                        data = json.dumps(data).encode()
                    req = urllib.request.Request(
                        f"http://127.0.0.1:{private if private_socket else public}"
                        + path,
                        data,
                        headers,
                        method=method,
                    )
                    try:
                        return urllib.request.urlopen(req, timeout=8)
                    except urllib.error.HTTPError as err:
                        return err

                def call(path, status=200, *args, **kwargs):
                    with open_request(path, *args, **kwargs) as res:
                        data = res.read()
                        assert res.status == status, (
                            mode,
                            path,
                            res.status,
                            status,
                            data,
                        )
                        assert res.headers.get("cache-control") == "no-store"
                        assert (
                            res.headers.get("set-cookie") is None
                            and res.headers.get("x-company-ai-bridge") is None
                            and res.headers.get("x-company-ai-subject") is None
                        )
                        return data, res.headers

                if mode == "disabled":
                    before = len(Gateway.calls)
                    assert (
                        b"ai_access_not_configured" in call("/company-ai/setup", 503)[0]
                    )
                    assert len(Gateway.calls) == before
                    continue
                if mode == "direct":
                    call("/company-ai/network-access")
                    assert Gateway.calls[-1][1]["x-company-ai-client-ip"] == "127.0.0.1"
                    call("/company-ai/setup", 403, h={"x-forwarded-for": "192.0.2.44"})
                    continue
                call("/company-ai/setup", 404, private_socket=True)
                before = len(Host.calls)
                call("/company-ai/setup", 403, ingress=False)
                call(
                    "/api/company-ai/devices",
                    403,
                    h={
                        "Cookie": "token=browser-a",
                        "X-Forwarded-For": "192.0.2.44, 203.0.113.10",
                    },
                )
                assert len(Host.calls) == before
                Gateway.broken = True
                call("/company-ai/setup", 503)
                Gateway.broken = False
                page, h = call("/company-ai/setup?user_code=example")
                assert (
                    b'data-api-prefix="/api/company-ai"' in page
                    and b'href="/auth"' in page
                    and h["content-security-policy"]
                )
                assert call("/company-ai/portal/start")[0] == b"company app"
                call("/company-ai/portal/outside.js", 404)
                call("/company-ai/downloads/not-allowed.exe", 404)
                p = "/company-ai/v1/antigravity/Start-CompanyAntigravity.ps1"
                script, h = call(p)
                assert (
                    script
                    and "Start-CompanyAntigravity.ps1" in h["content-disposition"]
                )
                call(p + "?filename=x", 400)
                call(
                    "/api/company-ai/devices", 401, h={"x-company-ai-subject": "spoof"}
                )
                call("/api/company-ai/devices", 401, h={"Cookie": "token=sk-read"})
                call(
                    "/api/company-ai/devices",
                    401,
                    h={"Authorization": "Bearer sk-read"},
                )
                call("/api/company-ai/devices", 401, h={"Cookie": "token=expired"})
                call("/api/company-ai/devices", 403, h={"Cookie": "token=pending"})
                for cookie, sub, admin in [
                    ("browser-a", "subject-alice", "0"),
                    ("browser-b", "subject-bob", "1"),
                ]:
                    _, h = call(
                        "/api/company-ai/devices",
                        202,
                        h={
                            "Cookie": "token=" + cookie,
                            "X-Company-AI-Admin": "1",
                            "X-Company-AI-Subject": "spoof",
                            "X-Company-AI-Bridge": "untrusted",
                            "X-Company-AI-Client-IP": "198.51.100.70",
                        },
                    )
                    path, up, _ = Gateway.calls[-1]
                    assert path == "/api/company-ai/devices" and (
                        up["x-company-ai-subject"],
                        up["x-company-ai-admin"],
                    ) == (sub, admin)
                    assert (
                        up["x-company-ai-client-ip"] == "192.0.2.44"
                        and "authorization" not in up
                        and h["retry-after"] == "9"
                    )
                db.execute("UPDATE \"user\" SET role='user' WHERE id='bob'")
                call("/api/company-ai/devices", 403, h={"Cookie": "token=browser-b"})
                db.execute(
                    'INSERT INTO "user" (id,role,oauth) SELECT %s,role,oauth FROM "user" WHERE id=%s',
                    ("duplicate", "alice"),
                )
                call("/api/company-ai/devices", 403, h={"Cookie": "token=browser-a"})
                db.execute('DELETE FROM "user" WHERE id=%s', ("duplicate",))
                before = len(Host.calls)
                for op in ("start", "poll", "ack"):
                    call(
                        "/api/company-ai/device/" + op,
                        202,
                        "POST",
                        b"",
                        {
                            "Cookie": "token=browser-a",
                            "Authorization": "Bearer sk-input",
                            "x-company-ai-subject": "spoof",
                        },
                    )
                    assert (
                        Gateway.calls[-1][2] == b"{}"
                        and "x-company-ai-subject" not in Gateway.calls[-1][1]
                        and "authorization" not in Gateway.calls[-1][1]
                    )
                assert len(Host.calls) == before
                call(
                    "/api/company-ai/devices/some/revoke",
                    202,
                    "POST",
                    b"",
                    {
                        "Authorization": "Bearer human-session",
                        "Origin": "https://example.test",
                        "X-Company-AI-Action": "1",
                        "Sec-Fetch-Site": "same-origin",
                    },
                )
                assert (
                    Gateway.calls[-1][1]["origin"] == "https://example.test"
                    and Gateway.calls[-1][1]["x-company-ai-action"] == "1"
                )
                call("/api/company-ai/device/start", 413, "POST", b"x" * 16001)
                call("/api/company-ai/device/start?credential=discard", 400, "POST", {})
                call(
                    "/company-ai/v1/messages?beta=true",
                    202,
                    "POST",
                    {"model": "fixture"},
                    {"x-api-key": "sk-device", "Anthropic-Beta": "flag"},
                )
                path, up, body = Gateway.calls[-1]
                assert (
                    path == "/company-ai/v1/messages"
                    and up["x-api-key"] == "sk-device"
                    and "x-company-ai-subject" not in up
                    and up["anthropic-beta"] == "flag"
                )
                call("/company-ai/v1/messages?beta=true&x=1", 400, "POST", {})
                call("/company-ai/v1/responses", 400, "POST", b"[]")
                call(
                    "/company-ai/v1/antigravity/v1beta:recordMetrics", 202, "POST", b""
                )
                with open_request(
                    "/company-ai/v1/antigravity/v1/chat/completions",
                    "POST",
                    {"stream": True},
                    {
                        "User-Agent": "fixture-agent",
                        "X-Goog-Api-Client": "fixture-client",
                        "Authorization": "Bearer sk-device",
                        "X-Company-AI-Subject": "spoof",
                    },
                ) as res:
                    assert (
                        res.status == 200
                        and res.headers["content-type"] == "text/event-stream"
                        and res.headers["x-accel-buffering"] == "no"
                    )
                    assert (
                        res.headers.get("set-cookie") is None
                        and res.headers.get("x-company-ai-bridge") is None
                    )
                    assert res.readline() == b"data: first\n"
                    Gateway.resume.set()
                    assert res.read() == b"\ndata: second\n\n"
                assert (
                    Gateway.calls[-1][1]["user-agent"] == "fixture-agent"
                    and Gateway.calls[-1][1]["x-goog-api-client"] == "fixture-client"
                    and Gateway.calls[-1][1]["authorization"] == "Bearer sk-device"
                )
            finally:
                Gateway.resume.set()
                proc.terminate()
                proc.wait(8)
        if launcher:
            native_group(
                launcher,
                binary,
                root,
                db,
                {k: v for k, v in cfg.items() if k not in ("PATH", "HOME")},
            )
        print(
            "WebUI Company AI bridge passed: peer/network, raw host session + PostgreSQL subject, forged headers, device/CSRF, bounded JSON/SDK query, SSE, assets and private listener"
        )


if __name__ == "__main__":
    run(*(Path(p).resolve(strict=True) for p in sys.argv[1:]))
