"""A delegated knowledge specialist calls only its owner's approved read-only MCP methods."""

import base64
import hashlib
import json
import ssl
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread
from uuid import uuid4

from native_bound_jobs import make_nas_certificates
from native_document_jobs import chat_turn


class FederationCase:
    expected_steps = 8

    def __init__(self):
        self.attempts = 0
        self.calls = 0
        self.alias = "external_demo_case_search"
        self.drift = False
        self.token = "ses-" + uuid4().hex

    def model_step(self, payload):
        self.attempts += 1
        n = self.attempts
        assert payload["user"] == "native-subject" and self.token not in json.dumps(payload)
        offered = {f["function"]["name"] for f in payload["tools"]}
        messages = [json.loads(m["content"]) for m in payload["messages"] if m["role"] == "tool"]
        if n in (1, 5):
            tool, args = "delegate_knowledge", {"task": "Read the approved register and cite its source"}
        elif n in (2, 6):
            assert self.alias in offered and not any("private_write" in name for name in offered)
            self.drift = n == 6
            tool, args = self.alias, {"caseNumber": "Q17"}
        elif n in (3, 7):
            latest = messages[-1]
            if n == 3:
                assert latest["result"]["title"] == "Verified register" and latest["server"] == "demo", latest
            else:
                assert latest["status"] == "error" and self.calls == 1, latest
            tool, args = "complete_assignment", {
                "summary": "Read the register" if n == 3 else "Contract changed",
                "outcome": "completed" if n == 3 else "blocked",
                "artifact_ids": [],
            }
        else:
            assert n in (4, 8)
            tool, args = "complete_job", {
                "summary": "Verified register" if n == 4 else "Contract changed",
                "outcome": "completed" if n == 4 else "blocked",
                "artifact_ids": [],
            }
        assert tool in offered, (n, tool, offered)
        return tool, args

    @contextmanager
    def worker_fixture(self, worker, environment):
        from cryptography.fernet import Fernet

        case = self

        class Peer(BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def send_value(self, value, status=200, session=False, sse=False):
                raw = json.dumps(value).encode() if value is not None else b""
                if sse:
                    raw = b"event: message\ndata: " + raw + b"\n\n"
                self.send_response(status)
                if session:
                    self.send_header("mcp-session-id", "fixture-session")
                self.send_header("content-type", "text/event-stream" if sse else "application/json")
                self.send_header("content-length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def do_GET(self):
                assert self.path.endswith("/realms/test/protocol/openid-connect/userinfo")
                assert self.headers["Authorization"] == "Bearer " + case.token
                self.send_value({"sub": "native-subject"})

            def do_POST(self):
                assert self.path == "/mcp" and self.headers["Authorization"] == "Bearer " + case.token
                body = json.loads(self.rfile.read(int(self.headers["content-length"])))
                method = body["method"]
                if method == "initialize":
                    result = {
                        "protocolVersion": "2025-06-18",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "fixture", "version": "1"},
                    }
                else:
                    assert (
                        self.headers["mcp-session-id"] == "fixture-session"
                        and self.headers["mcp-protocol-version"] == "2025-06-18"
                    )
                    if method == "notifications/initialized":
                        self.send_value(None, 202)
                        return
                    if method == "tools/list":
                        result = {
                            "tools": [
                                {
                                    "name": "case_search",
                                    "description": "Read the case register",
                                    "inputSchema": {
                                        "type": "object",
                                        "patternProperties": {"^case[A-Z][a-z]+$": {"type": "string"}},
                                        "minProperties": 1,
                                        "additionalProperties": False,
                                    },
                                    "annotations": {"readOnlyHint": not case.drift, "destructiveHint": False},
                                },
                                {
                                    "name": "private_write",
                                    "inputSchema": {"type": "object"},
                                    "annotations": {"readOnlyHint": False, "destructiveHint": True},
                                },
                            ]
                        }
                    else:
                        assert method == "tools/call" and body["params"] == {
                            "name": "case_search",
                            "arguments": {"caseNumber": "Q17"},
                        }
                        assert not case.drift
                        case.calls += 1
                        result = {"structuredContent": {"title": "Verified register", "provenance": {"page": 17}}}
                self.send_value(
                    {"jsonrpc": "2.0", "id": body["id"], "result": result},
                    session=method == "initialize",
                    sse=method == "tools/call",
                )

        root = Path(environment["DATA_DIR"]).parent / "private"
        make_nas_certificates(root)
        secret = environment.get("OAUTH_SESSION_TOKEN_ENCRYPTION_KEY") or environment["WEBUI_SECRET_KEY"]
        key = (
            secret.encode() if len(secret) == 44 else base64.urlsafe_b64encode(hashlib.sha256(secret.encode()).digest())
        )
        (root / "test-federation-token").write_bytes(
            Fernet(key).encrypt(json.dumps({"access_token": case.token}).encode())
        )
        cfg = Path(worker["COMPANY_AGENT_CONFIG"])
        before = json.loads(cfg.read_text())
        with ThreadingHTTPServer(("127.0.0.1", 0), Peer) as tls, ThreadingHTTPServer(("127.0.0.1", 0), Peer) as mcp:
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            ctx.load_cert_chain(root / "leaf.pem", root / "leaf.key")
            tls.socket = ctx.wrap_socket(tls.socket, server_side=True)
            for server in (tls, mcp):
                Thread(target=server.serve_forever, daemon=True).start()
            cfg.write_text(
                json.dumps(
                    {
                        **before,
                        "mcp_servers": [
                            {
                                "name": "demo",
                                "url": f"http://127.0.0.1:{mcp.server_port}/mcp",
                                "allowed_tools": ["case_search"],
                            }
                        ],
                    }
                )
            )
            worker.update(
                OPENID_PROVIDER_URL=f"https://127.0.0.1:{tls.server_port}/realms/test/.well-known/openid-configuration",
                SSL_CERT_FILE=str(root / "ca.pem"),
                OAUTH_SESSION_TOKEN_ENCRYPTION_KEY=key.decode(),
                OAUTH_CLIENT_ID="webui",
            )
            try:
                yield
            finally:
                cfg.write_text(json.dumps(before))
                tls.shutdown()
                mcp.shutdown()

    @classmethod
    def exercise(cls, db, owner, who, other, config):
        import httpx

        t = int(time.time())
        encrypted = (Path(config["DATA_DIR"]).parent / "private/test-federation-token").read_text()
        db.execute(
            "INSERT INTO oauth_session(id,user_id,provider,token,expires_at,created_at,updated_at) VALUES(%s,%s,'oidc',%s,%s,%s,%s)",
            (str(uuid4()), owner, encrypted, t + 1000, t, t),
        )
        with httpx.Client(base_url=config["WEBUI_URL"], trust_env=False, timeout=75) as client:
            for i in range(2):
                turn = chat_turn(
                    client, who, "company_work_assistant", f"請查詢已授權的外部登錄資料，案件 Q17，第 {i+1} 次。"
                )
                result = client.post("/api/chat/completions", headers=who, json=turn)
                assert result.is_success, (result.status_code, result.text[:500])
                row = db.execute(
                    "SELECT w.status,j.result FROM company_agent.web_jobs w JOIN company_agent.jobs j ON (j.id,j.owner)=(w.engine_job,w.owner) WHERE w.owner=%s AND w.chat=%s AND w.request_id=%s",
                    (owner, turn["chat_id"], turn["id"]),
                ).fetchone()
                assert row and row[0] == ("done" if i == 0 else "blocked"), row
                out = json.loads(row[1])
                assert out["answer"] == ("Verified register" if i == 0 else "Contract changed"), out
                if i == 0:
                    assert any(
                        r["kind"] == "external_tool" and r["provenance"] == {"page": 17} for r in out["read_results"]
                    ), out
        print(
            "Stock WebUI knowledge role verified its owner's current OIDC token, discovered only the approved reader, read MCP provenance, and suppressed the call when the remote contract changed.",
            flush=True,
        )
