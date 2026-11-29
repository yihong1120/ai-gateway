"""Run WebUI's own dynamic Function loaders and user lookup against disposable PostgreSQL."""

import asyncio
from contextlib import ExitStack
from datetime import UTC, datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib.resources import files
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

import aiohttp
import psycopg

WORKSPACE = Path(__file__).resolve().parents[3]
sys.path[:0] = [
    str(WORKSPACE.parent),
    str(WORKSPACE / "tests"),
    str(WORKSPACE / "crates/eip-workbench/host"),
]
from postgres_fixture import postgres


class Logs(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        uri = urlsplit(self.path)
        assert uri.path == "/spend/logs/v2"
        assert self.headers.get("authorization") == "Bearer test-spend-only"
        query = parse_qs(uri.query)
        assert query["end_user"] == ["pay-alice"]
        self.server.requests.append(query)
        self.send_response(503 if self.server.mode == "unavailable" else 200)
        self.send_header("content-type", "application/json")
        self.end_headers()
        mode = self.server.mode
        rows = self.server.rows if mode != "empty" else []
        page = int(query["page"][0])
        payload = {
            "data": rows[:2] if page == 1 else rows[2:],
            "total_pages": 2,
            "total_is_capped": mode == "capped",
        }
        if mode == "malformed":
            payload["data"] = [{"end_user": "pay-alice"}]
        self.wfile.write(json.dumps(payload).encode())


async def scenario(db, server, base, root):
    from fastapi import FastAPI
    from starlette.requests import Request
    from open_webui import functions as pipes
    from open_webui.utils import filter as filters
    from open_webui.models.users import Users
    from examples.ai_usage.adapters.webui import settings_from_environment
    from examples.ai_usage.presentation import render_daily_usage
    from examples.ai_usage.services.litellm_usage import (
        LiteLLMUsageClient,
        build_daily_usage_response,
    )
    import httpx
    import native_usage_functions as host

    for owner, role, subject in [
        ("alice", "user", "pay-alice"),
        ("bob", "user", "pay-bob"),
        ("inactive", "pending", "waiting"),
    ]:
        await Users.insert_new_user(
            owner,
            owner,
            owner + "@fixture.invalid",
            role=role,
            oauth={
                "oidc": {"sub": subject},
                "enterprise": {
                    "sub": " long " + ("z" * 300) + " " if owner == "alice" else owner
                },
            },
        )
    clock = int(time.time())
    for fid, kind, filename in [
        ("my_daily_usage", "pipe", "my_daily_usage_pipe.py"),
        ("keycloak_subject_budget", "filter", "keycloak_subject_budget_filter.py"),
    ]:
        src = files("examples.openwebui.functions").joinpath(filename).read_text()
        db.execute(
            "INSERT INTO function(id,user_id,name,type,content,meta,valves,is_active,is_global,updated_at,created_at) VALUES (%s,%s,%s,%s,%s,%s,%s,true,%s,%s,%s)",
            (fid, "owner", fid, kind, src, "{}", "{}", kind == "filter", clock, clock),
        )
    db.execute(
        "INSERT INTO model(id,user_id,name,is_active,params,meta,created_at,updated_at) VALUES ('my_daily_usage','operator','quota',true,'{}','{}',%s,%s)",
        (clock, clock),
    )
    for group, parent in [("usage-team", None), ("subteam", "usage-team")]:
        db.execute(
            'INSERT INTO "group"(id,user_id,name,description,created_at,updated_at,parent_group_id) VALUES(%s,%s,%s,%s,%s,%s,%s)',
            (group, "owner", group, "", clock, clock, parent),
        )
    db.execute(
        "INSERT INTO group_member(id,group_id,user_id,created_at,updated_at) VALUES ('member','subteam','alice',%s,%s)",
        (clock, clock),
    )
    db.execute(
        "INSERT INTO access_grant(id,resource_type,resource_id,principal_type,principal_id,permission,created_at) VALUES ('quota-grant','model','my_daily_usage','group','usage-team','read',%s)",
        (clock,),
    )
    request = Request({"type": "http", "app": FastAPI(), "headers": []})
    host.install()
    host.install()
    daily = await pipes.get_function_module_by_id(request, "my_daily_usage")
    filt = await filters.get_function_module(request, "keycloak_subject_budget")
    assert daily.pipe.__module__ == filt.inlet.__module__ == host.__name__
    alice = {"id": "alice", "oauth": {"oidc": {"sub": "injected"}}}
    body = {
        "model": "fixture",
        "messages": [{"role": "user", "content": "private input"}],
        "metadata": {"actor": "spoof"},
        "stream": True,
    }
    sent = await filt.inlet(body, __user__=alice)
    assert sent is body and sent == {
        "model": "fixture",
        "messages": [{"role": "user", "content": "private input"}],
        "metadata": {"actor": "spoof"},
        "stream": True,
        "user": "pay-alice",
    }
    assert await filt.inlet({"user": "pay-alice"}, __user__=alice) == {
        "user": "pay-alice"
    }

    async def rejected(user, override, message):
        try:
            await filt.inlet({"user": override}, __user__=user)
        except ValueError as exc:
            assert str(exc) == message, (message, str(exc))
        else:
            raise AssertionError("unverified subject accepted")

    await rejected(
        alice,
        "pay-bob",
        "The request user does not match the authenticated Keycloak subject",
    )
    await rejected({"id": "inactive"}, None, host.IDENTITY)
    await rejected({"oauth": {"oidc": {"sub": "pay-alice"}}}, None, host.IDENTITY)
    db.execute(
        'UPDATE "user" SET oauth=%s WHERE id=%s',
        (json.dumps({"oidc": {"sub": "pay-bob"}}), "bob"),
    )
    filt.valves.oidc_provider = "enterprise"
    assert (await filt.inlet({}, __user__=alice))["user"] == " long " + "z" * 300 + " "
    filt.valves.oidc_provider = "oidc"

    async def quota(user=alice):
        return await daily.pipe(
            {"user": "pay-bob", "subject": "forged"}, __user__=user, __request__=request
        )

    answer = await quota()
    settings = settings_from_environment()
    async with httpx.AsyncClient() as transport:
        window = LiteLLMUsageClient(settings, transport).current_window()
    mine = [row for row in server.rows if row["end_user"] == "pay-alice"]
    expected = render_daily_usage(
        build_daily_usage_response(
            settings=settings, window=window, rows=mine, record_limit=0
        )
    )
    assert answer == expected, (answer, expected)
    assert (
        len(server.requests) == 2
        and "pay-alice" not in answer
        and "other-model" not in answer
    )
    for mode, fragment in [
        ("empty", "今天尚無可歸屬於你的模型請求"),
        ("capped", "用量紀錄不完整"),
        ("malformed", "目前無法讀取"),
        ("unavailable", "目前無法讀取"),
    ]:
        server.mode = mode
        answer = await quota()
        assert fragment in answer, (mode, answer)
        if mode != "empty":
            assert "US$" not in answer
    server.mode = "normal"
    num = len(server.requests)
    db.execute("DELETE FROM access_grant WHERE id='quota-grant'")
    assert "權限" in await quota() and "權限" in await quota({"id": "bob"})
    assert "Keycloak" in await quota({"id": "inactive"})
    db.execute(
        'UPDATE "user" SET oauth=%s WHERE id=%s',
        (json.dumps({"oidc": {"sub": "pay-alice"}}), "bob"),
    )
    await rejected(alice, None, host.IDENTITY)
    assert "Keycloak" in await quota() and len(server.requests) == num
    async with aiohttp.ClientSession() as http:
        for op in ("budget-subject", "daily-usage"):
            async with http.post(
                base + "/functions/" + op, json={"owner": "alice"}
            ) as res:
                assert res.status == 404
    async with aiohttp.ClientSession(
        connector=aiohttp.UnixConnector(path=str(root / "functions.sock"))
    ) as http:
        async with http.post(
            "http://localhost/functions/daily-usage",
            json={"owner": "alice", "subject": "pay-alice"},
        ) as res:
            assert res.status == 422
    db.execute(
        "UPDATE function SET content=content || chr(10) || '# privately customized' WHERE id='my_daily_usage'"
    )
    customized = await pipes.get_function_module_by_id(request, "my_daily_usage")
    assert customized.pipe.__module__ != host.__name__
    print(
        "WebUI stock loader + live user directory, request identity/filter valves, private daily ledger, receipt parity, access revocation and TCP isolation passed."
    )


def main():
    binary = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory() as tmp, postgres() as dsn, ExitStack() as stack:
        root = Path(tmp)
        for name in ("static", "state", "cache", "source"):
            (root / name).mkdir(mode=0o700)
        (root / "source/static").mkdir()
        server = ThreadingHTTPServer(("127.0.0.1", 0), Logs)
        stamp = datetime.now(UTC).isoformat()
        server.mode = "normal"
        server.requests = []
        server.rows = [
            {
                "model": m,
                "provider": "fixture",
                "end_user": owner,
                "startTime": stamp,
                "spend": spend,
                "total_tokens": tokens,
            }
            for m, owner, spend, tokens in [
                ("cloud", "pay-alice", 0.023456, 1478),
                ("other-model", "pay-bob", 4, 200),
                ("offline", "pay-alice", 0, 23),
            ]
        ]
        threading.Thread(target=server.serve_forever, daemon=True).start()
        stack.callback(server.server_close)
        stack.callback(server.shutdown)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        env = {
            "PATH": os.environ["PATH"],
            "HOME": tmp,
            "PYTHONPATH": os.pathsep.join(sys.path),
            "PYTHON_DOTENV_DISABLED": "1",
            "WEBUI_SECRET_KEY": "isolated-fixture-webui-key",
            "WEBUI_AUTH": "true",
            "DATABASE_URL": dsn,
            "DATA_DIR": str(root / "state"),
            "STATIC_DIR": str(root / "static"),
            "FRONTEND_BUILD_DIR": str(root / "source"),
            "CACHE_DIR": str(root / "cache"),
            "OFFLINE_MODE": "true",
            "HF_HUB_OFFLINE": "1",
            "ENABLE_PERSISTENT_CONFIG": "false",
            "ENABLE_PIP_INSTALL_FRONTMATTER_REQUIREMENTS": "false",
            "RUST_VISIONNAIRE_CHAT_LISTEN": f"127.0.0.1:{port}",
            "RUST_AGENT_PIPE_SOCKET": str(root / "functions.sock"),
            "RUST_WEBUI_USAGE_FUNCTIONS": "1",
            "LITELLM_USAGE_READER_KEY": "test-spend-only",
            "LITELLM_DAILY_BUDGET_USD": "2.50",
            "LITELLM_USAGE_BASE_URL": f"http://127.0.0.1:{server.server_port}",
            "AI_USAGE_LOCAL_MODEL_NAMES": "offline",
        }
        with patch.dict(os.environ, env, clear=True):
            proc = subprocess.Popen([binary], env=env)
            stack.callback(lambda: (proc.terminate(), proc.wait(timeout=5)))
            for _ in range(150):
                if (root / "functions.sock").exists():
                    break
                if proc.poll() is not None:
                    raise RuntimeError("Rust usage bridge failed to start")
                time.sleep(0.03)
            assert (root / "functions.sock").stat().st_mode & 0o777 == 0o600
            with psycopg.connect(dsn, autocommit=True) as db:
                asyncio.run(scenario(db, server, f"http://127.0.0.1:{port}", root))


if __name__ == "__main__":
    main()
