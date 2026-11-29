"""Exercise EIP credential consent and session interoperability using a local Netask server."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import threading
from urllib.parse import parse_qs
from unittest.mock import patch

import httpx
from examples.official_document_workflow.infrastructure.eip.netask import Netask
from examples.official_document_workflow.infrastructure.storage.automation_store import (
    AutomationStore,
)


async def verify(post, get, state, resources, shim, dsn, key, stack):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, data):
            self.send_response(200)
            self.end_headers()
            self.wfile.write(data.encode())

        def do_GET(self):
            assert self.path == "/login"
            self.reply('<input name="_token" value="fixture-token">')

        def do_POST(self):
            values = parse_qs(
                self.rfile.read(int(self.headers["Content-Length"])).decode()
            )
            if self.path == "/rpc2.php":
                assert values["__rpcname"] == ["Office3Login"] and values[
                    "GroupName"
                ] == ["imageol"]
                account = values["login_name"][0]
                accepted = values["login_passwd"] == ["fixture-pass"]
                self.reply(
                    "var data = "
                    + json.dumps(
                        [
                            [int(accepted)],
                            [],
                            ["", f"u{100 if account == 'same' else 200},fixture"],
                        ]
                    )
                    + ";"
                )
            else:
                assert self.path == "/tw/findex.php" and values["_token"] == [
                    "fixture-token"
                ]
                self.reply("<html>fixture</html>")

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.server_close)
    stack.callback(server.shutdown)

    class Loopback(httpx.AsyncBaseTransport):
        def __init__(self):
            self.inner = httpx.AsyncHTTPTransport()

        async def handle_async_request(self, request):
            target = request.url.copy_with(
                scheme="http", host="127.0.0.1", port=server.server_port
            )
            return await self.inner.handle_async_request(
                httpx.Request(
                    request.method,
                    target,
                    headers=request.headers,
                    content=await request.aread(),
                )
            )

        async def aclose(self):
            await self.inner.aclose()

    from native_binding import install_login
    from native_calendar import install

    class FixtureNetask(Netask):
        pass

    install_login(FixtureNetask, install())

    def factory():
        return FixtureNetask(
            httpx.AsyncClient(
                transport=Loopback(), trust_env=False, follow_redirects=False
            )
        )

    db = AutomationStore(key, dsn=dsn, schema="eip_contract")
    original = resources.store
    resources.store = db

    async def link(who, account="same", password="fixture-pass", **fields):
        return await post(
            "link",
            {"account": account, "password": password, "accept_http": True, **fields},
            owner=who,
        )

    try:
        with patch.object(shim, "Netask", side_effect=factory):
            for who in ("alice", "bob"):
                assert (await post("unlink", {}, owner=who)).json() == {"linked": False}
            assert (
                await post(
                    "link", {"account": "x", "password": "y", "accept_http": False}
                )
            ).status_code == 422
            assert (
                await link("alice", enable_auto=True, save_credentials=False)
            ).status_code == 422
            assert (await post("session/restore", {}, owner="alice")).status_code == 400
            ephemeral = await link("alice")
            assert ephemeral.status_code == 200, ephemeral.text
            assert (
                set(ephemeral.json()) == {"expires", "linked"}
                and db.account("alice") is None
            )
            assert state.links["alice"].adapter.user_id == "100"
            saved = await link("alice", enable_auto=False, save_credentials=True)
            assert saved.status_code == 200, saved.text
            cfg = db.account("alice", secrets=True)
            assert (
                not cfg["enabled"]
                and cfg["password"] == "fixture-pass"
                and cfg["identity"] == "100"
            )
            from status_contract import verify as verify_status

            await verify_status(get, db, resources, cfg["generation"])
            old = state.links["alice"]
            old.documents["fixture-handle"] = {"id": "7", "folder": "inbox"}
            restored = await post("session/restore", {}, owner="alice")
            assert restored.status_code == 200, restored.text
            assert old is state.links["alice"] and "fixture-handle" in old.documents
            clash = await link("bob", enable_auto=True)
            assert (
                clash.status_code == 400
                and db.account("bob") is None
                and "bob" not in state.links
            )
            rejected = await link("alice", password="invalid")
            assert rejected.status_code == 400 and old is state.links["alice"]
            opt = await link("alice", enable_auto=True)
            assert opt.status_code == 200, opt.text
            bound = db.account("alice")
            assert (
                bound["enabled"]
                and bound["scan_start"] == cfg["scan_start"]
                and bound["generation"] != cfg["generation"]
            )
            assert old.generation != state.links["alice"].generation
            paused = await post("automatic/pause", {}, owner="alice")
            assert paused.json() == {"paused": True}
            config = db.account("alice", secrets=True)
            assert not config["enabled"] and config["generation"] != bound["generation"]
            assert config["password"] == "fixture-pass"
            assert (await post("session/restore", {}, owner="alice")).status_code == 200
            assert config["generation"] == state.links["alice"].binding_generation
            assert (await post("unlink", {}, owner="alice")).json() == {"linked": False}
            assert db.account("alice") is None and "alice" not in state.links
            assert (await post("session/restore", {}, owner="alice")).status_code == 400
            assert (await link("bob", enable_auto=True)).status_code == 200
            for _ in range(3):
                assert (await link("bob", password="wrong")).status_code == 400
            throttled = await link("bob", account="other")
            assert throttled.status_code == 400 and "五分鐘" in throttled.text
            assert db.account("bob")["identity"] == "100"
            assert (await post("unlink", {}, owner="bob")).json() == {"linked": False}
    finally:
        resources.store = original
    print(
        "Native binding HTTP contract passed transient/save/opt-in, encrypted readback, live session restore, duplicate identity, revocation, rate limit and canonical local Netask login."
    )
