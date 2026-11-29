"""Exercise the real native workbench HTTP and WebUI Unix adapter against scratch PG."""

from __future__ import annotations

import asyncio
from contextlib import ExitStack, nullcontext
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import AsyncMock

import httpx
import psycopg
from cryptography.fernet import Fernet

workspace = Path(__file__).resolve().parents[3]
sys.path[:0] = [
    str(workspace.parent),
    str(workspace / "tests"),
    str(Path(__file__).resolve().parents[1] / "host"),
]
from tests.eip_webui import load_application_modules

load_application_modules()
import eip_workbench_host as shim
from examples.official_document_workflow.infrastructure.storage.migrations import (
    migrate,
)
from examples.official_document_workflow.infrastructure.storage.state import State, Link
from examples.shared.runtime.workers import WorkerHealth
from service_contracts import port, ready


async def scenario(stack):
    root = Path(stack.enter_context(TemporaryDirectory(prefix="manual-eip-")))
    socket = root / "database"
    socket.mkdir()
    pg = Path(subprocess.check_output(["pg_config", "--bindir"], text=True).strip())
    args = [
        pg / "initdb",
        "-D",
        root / "db",
        "-U",
        "fixture",
        "--auth-host=reject",
        "--auth-local=trust",
        "--encoding=UTF8",
        "--no-locale",
    ]
    subprocess.run(args, check=True, stdout=subprocess.DEVNULL)
    subprocess.run(
        [
            pg / "pg_ctl",
            "-D",
            root / "db",
            "-l",
            root / "log",
            "-o",
            f"-c listen_addresses='' -k {socket} -p 15432",
            "-w",
            "start",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    stack.callback(
        subprocess.run,
        [pg / "pg_ctl", "-D", root / "db", "-m", "immediate", "stop"],
        stdout=subprocess.DEVNULL,
    )
    dsn = f"postgresql://fixture@localhost:15432/postgres?host={socket}"
    migrate(dsn, "eip_contract")
    import calendar_http

    calendar_http.company_schema(dsn)
    key = root / "key"
    key.write_bytes(Fernet.generate_key())
    key.chmod(0o600)
    p = port()
    base = f"http://127.0.0.1:{p}"

    class Web(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            token = self.headers.get("Authorization", "").removeprefix("Bearer ")
            code = 200
            if token not in ("alice", "bob", "pending", "admin"):
                code = 401
                value = {"detail": "Unauthorized"}
            elif self.path == "/api/v1/auths/":
                value = {
                    "id": token,
                    "role": "pending"
                    if token == "pending"
                    else ("admin" if token == "admin" else "user"),
                }
            elif self.path.startswith("/api/v1/eip/status"):
                value = {
                    "automatic": None,
                    "jobs": [{"id": "legacy-" + token, "status": "done"}],
                }
            elif self.path.endswith("/legacy-job"):
                value = {"status": "done"}
            else:
                code = 404
                value = {}
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps(value).encode())

    web = ThreadingHTTPServer(("127.0.0.1", 0), Web)
    threading.Thread(target=web.serve_forever, daemon=True).start()
    stack.callback(web.server_close)
    stack.callback(web.shutdown)
    state = State()
    for owner in ("alice", "bob"):
        state.jobs["legacy-" + owner] = {
            "owner": owner,
            "expires": time.time() + 3600,
            "status": "done",
        }
    resources = SimpleNamespace(
        bind=nullcontext,
        store=SimpleNamespace(account=lambda owner: None),
        state=state,
        health={n: WorkerHealth() for n in ("scheduler", "outputs", "cleanup")},
    )
    resources.health["scheduler"].status = "backoff"
    resources.health["scheduler"].failures = 3
    resources.health["scheduler"].last_error_type = "FixtureFailure"
    resources.health["cleanup"].beat()
    fixture = (
        workspace / "crates/document-workflow/tests/fixtures/native.pdf"
    ).read_bytes()
    docs = [
        {
            "id": str(i),
            "subject": "案" + str(i),
            "date": "2026-06-09 01:02:03",
            "folder": "inbox",
        }
        for i in range(2)
    ]

    def attachments(id, folder):
        assert folder == "inbox"
        return [
            {"name": str(id) + key + ".pdf", "url": "/fo/" + str(id) + key}
            for key in ("a", "b")
        ]

    files = {}

    async def save(owner, spool, name):
        assert spool.read() == fixture and owner == "alice"
        files[name] = "source-" + name
        return SimpleNamespace(id=files[name])

    started = asyncio.Event()
    release = asyncio.Event()
    plans = []

    async def analyze(owner, ids, instruction, emit, *, groups):
        assert owner == "alice"
        plans.append((ids, groups, instruction))
        await emit({"type": "status", "data": {"description": "正在分析"}})
        started.set()
        await release.wait()
        return {
            "status": "partial",
            "message": "部分完成",
            "summary": "一個檔案",
            "files": [{"id": "output", "name": "結果.docx"}],
            "errors": ["需要核對"],
            "notices": [],
        }

    shim.store_source = save
    shim.process_sources = analyze
    shim.verified_user = AsyncMock(
        side_effect=lambda owner: {
            "id": owner,
            "role": "admin" if owner == "admin" else "user",
        }
    )
    for who in ("alice", "bob"):
        adapter = SimpleNamespace(
            user_id="eip-" + who,
            documents=AsyncMock(return_value=docs),
            attachments=AsyncMock(side_effect=attachments),
            download=AsyncMock(side_effect=lambda *args: io.BytesIO(fixture)),
            close=AsyncMock(),
        )
        state.links[who] = Link(adapter, "account-" + who)
    path = root / "host.sock"
    shim_svr = await asyncio.start_unix_server(
        lambda r, w: shim.connection(resources, r, w), str(path)
    )
    path.chmod(0o600)
    env = {k: os.environ[k] for k in ("PATH", "HOME") if k in os.environ} | {
        "EIP_DATABASE_URL": dsn,
        "EIP_AUTOMATION_KEY_FILE": str(key),
        "EIP_DB_SCHEMA": "eip_contract",
        "RUST_EIP_HOST_SOCKET": str(path),
        "EIP_WEBUI_ORIGIN": "https://example.test",
        "COMPANY_AGENT_WEBUI_URL": f"http://127.0.0.1:{web.server_port}",
        "RUST_EIP_WORKBENCH_LISTEN": f"127.0.0.1:{p}",
        "COMPANY_AGENT_DATABASE_URL": dsn,
        "COMPANY_AGENT_DB_SCHEMA": "company_agent_calendar",
    }

    def launch():
        proc = subprocess.Popen([workspace / "target/debug/eip-workbench"], env=env)
        stack.callback(
            lambda: (proc.terminate(), proc.wait(5)) if proc.poll() is None else None
        )
        ready(p, proc)
        return proc

    proc = launch()
    async with (
        shim_svr,
        httpx.AsyncClient(base_url=base, trust_env=False, timeout=12) as client,
    ):
        os.environ["RUST_EIP_BIN_DIR"] = str(workspace / "target/debug")
        await calendar_http.scenario(client, resources, dsn)

        def headers(owner="alice", origin="https://example.test"):
            return {
                "Origin": origin,
                "X-EIP-Action": "1",
                "Authorization": "Bearer " + owner,
            }

        async def post(path, body, **opts):
            return await client.post(
                "/api/v1/eip/" + path, headers=headers(**opts), json=body
            )

        async def get(path, owner="alice"):
            return await client.get("/api/v1/eip/" + path, headers=headers(owner))

        assert (await get("health", "missing")).status_code == 401
        assert (await get("health", "alice")).status_code == 403
        assert (
            await client.get("/internal/runtime-capacity", headers=headers("bob"))
        ).status_code == 403
        health = await get("health", "admin")
        assert (
            health.status_code == 200 and health.headers["cache-control"] == "no-store"
        )
        assert set(health.json()["workers"]) == {"scheduler", "cleanup", "outputs"}
        scheduler = health.json()["workers"]["scheduler"]
        assert (
            scheduler["failures"] == 3
            and scheduler["status"] == "backoff"
            and scheduler["last_error_type"] == "FixtureFailure"
        )
        assert health.json()["workers"]["cleanup"]["successes"] == 1
        window = {
            "folder": "inbox",
            "start": "2026-06-01",
            "end": "2026-06-18",
            "page": 0,
        }
        for status, opts in (
            (403, {"origin": "https://foreign.test"}),
            (401, {"owner": "missing"}),
            (403, {"owner": "pending"}),
        ):
            assert (await post("documents", window, **opts)).status_code == status
        r = await post("documents", window)
        assert r.status_code == 200, r.text
        handles = [d["handle"] for d in r.json()["documents"]]
        assert "folder" not in r.text and "/fo/" not in r.text
        picks = []
        for handle in handles:
            r = await post("attachments", {"handle": handle})
            assert r.status_code == 200, r.text
            picks.append([x["handle"] for x in r.json()["attachments"]])
            assert "/fo/" not in r.text
        assert (
            await post("attachments", {"handle": handles[0]}, owner="bob")
        ).status_code == 400
        chosen = [*picks[0], picks[1][0]]
        body = {"handles": chosen, "instruction": "產生 Word 及 CSV"}
        assert (
            await post("process", dict(body, groups=[["forged"]]))
        ).status_code == 422
        assert (await post("process", body, owner="bob")).status_code == 400
        r = await post("process", body)
        assert r.status_code == 200, r.text
        job = r.json()["job_id"]
        await asyncio.wait_for(started.wait(), 6)
        runtime = await client.get(
            "/internal/runtime-capacity", headers=headers("admin")
        )
        assert runtime.status_code == 200, runtime.text
        assert runtime.json()["native_manual"] == {
            "limit": 4,
            "active": 1,
            "waiting": 0,
        }
        assert "owner" not in runtime.text and "alice" not in runtime.text
        assert (await post("process", body)).status_code == 409
        assert (await get("jobs/" + job, "bob")).status_code == 404
        assert (await get("jobs/" + job)).json()["progress"] == "正在分析"
        release.set()

        async def done(id):
            for _ in range(200):
                r = await get("jobs/" + id)
                if r.json()["status"] not in ("running", "queued"):
                    return r.json()
                await asyncio.sleep(0.02)
            raise AssertionError("job stayed active")

        entry = await done(job)
        assert entry["status"] == "partial" and entry["files"][0]["id"] == "output"
        assert plans[0] == (
            ["source-0a.pdf", "source-0b.pdf", "source-1a.pdf"],
            [["source-0a.pdf", "source-0b.pdf"], ["source-1a.pdf"]],
            body["instruction"],
        )
        listing = (await get("status?automatic_page=2")).json()["jobs"]
        assert [j["id"] for j in listing] == ["legacy-alice", job]
        assert len((await get("status", "bob")).json()["jobs"]) == 1
        assert (await get("jobs/legacy-alice")).json() == {"status": "done"}
        with psycopg.connect(dsn) as db:
            encrypted = db.execute(
                "SELECT plan FROM eip_contract.native_manual_jobs WHERE id=%s", (job,)
            ).fetchone()[0]
            assert b"/fo/" not in encrypted
            data = json.loads(Fernet(key.read_bytes()).decrypt(bytes(encrypted)))
            assert data["owner"] == "alice" and len(data["value"]["selected"]) == 3
        state.links["alice"].generation = "changed"
        assert (await post("process", body)).status_code == 400
        # Restart while an authorized semantic call is in flight. The result is
        # retained for review and the processing call is never automatically replayed.
        d = (await post("documents", window)).json()["documents"][0]["handle"]
        k = (await post("attachments", {"handle": d})).json()["attachments"][0][
            "handle"
        ]
        started.clear()
        release.clear()
        interrupted = (await post("process", {"handles": [k]})).json()["job_id"]
        await asyncio.wait_for(started.wait(), 6)
        runtime = await client.get(
            "/internal/runtime-capacity", headers=headers("admin")
        )
        assert runtime.status_code == 200, runtime.text
        assert runtime.json()["native_manual"] == {
            "limit": 4,
            "active": 1,
            "waiting": 0,
        }
        assert "owner" not in runtime.text and "alice" not in runtime.text
        proc.kill()
        proc.wait()
        release.set()
        await asyncio.sleep(0.05)
        proc = launch()
        failed = await done(interrupted)
        assert failed["status"] == "error" and failed["source_ids"] == ["source-0a.pdf"]
        assert (await get("jobs/" + job)).json()["status"] == "partial"
        assert len(plans) == 2
        from bindings_contract import verify as verify_bindings

        await verify_bindings(post, get, state, resources, shim, dsn, key, stack)
        from pending_contract import verify as verify_pending

        await verify_pending(dsn, key)
    print(
        "Manual workbench passed real Rust HTTP/Unix host bridge/postgres group plans, owner isolation, live progress, duplicate admission, backend rebind and interrupted-work recovery."
    )


if __name__ == "__main__":
    with ExitStack() as stack:
        asyncio.run(scenario(stack))
