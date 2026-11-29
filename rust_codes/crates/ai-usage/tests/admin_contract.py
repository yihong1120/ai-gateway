"""Compare live Python and Rust admin APIs using disposable directory and ledger data.

Build the ai-usage binary first, then run with this repo's ai-usage, identity-services
and cryptography Python dependencies and PostgreSQL's initdb/pg_ctl installed.
"""

from __future__ import annotations

import json
import math
import os
import subprocess
import sys
import threading
import time
from contextlib import ExitStack
from datetime import datetime, time as day_time, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import parse_qs, quote, urlsplit
from uuid import uuid4
from zoneinfo import ZoneInfo

import jwt
import psycopg
from cryptography.hazmat.primitives.asymmetric import rsa

WORKSPACE = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(WORKSPACE / "tests"))
from service_contracts import call, port, ready, start

DOCUMENT = "a" * 64


def seed(dsn, tenant):
    foreign = uuid4()
    with psycopg.connect(dsn) as db:
        db.execute("""
            CREATE TABLE tenants(id uuid PRIMARY KEY, status text);
            CREATE TABLE group_info(id integer PRIMARY KEY, name text);
            CREATE TABLE users(id integer PRIMARY KEY, username text, role text, status text, group_id integer, tenant_id uuid);
            CREATE TABLE user_identities(user_id integer, provider text, provider_user_id text);
            CREATE TABLE user_profiles(user_id integer, family_name text, middle_name text, given_name text);
            INSERT INTO group_info VALUES(1,'Local'),(2,'Sister'),(3,'External');
            INSERT INTO user_profiles VALUES(3,'王','','明');
        """)
        db.execute(
            "INSERT INTO tenants VALUES(%s,'active'),(%s,'active')", (tenant, foreign)
        )
        for id, name, subject, role, group, company in (
            (1, "ChangDar", "chief", "admin", None, tenant),
            (2, "manager", "managed", "admin", 1, tenant),
            (3, "alice", "alice", "user", 1, tenant),
            (4, "unlinked", None, "user", 1, tenant),
            (5, "bob", "bob", "user", 2, tenant),
            (6, "external", "foreign", "admin", 3, foreign),
        ):
            db.execute(
                "INSERT INTO users VALUES(%s,%s,%s,'active',%s,%s)",
                (id, name, role, group, company),
            )
            if subject:
                db.execute(
                    "INSERT INTO user_identities VALUES(%s,'keycloak',%s)",
                    (id, subject),
                )


def upstream(stack, signer, start_of_day):
    jwk = json.loads(jwt.algorithms.RSAAlgorithm.to_jwk(signer.public_key())) | {
        "kid": "test",
        "alg": "RS256",
        "use": "sig",
    }

    def row(seconds, **values):
        return {
            "startTime": (start_of_day + timedelta(seconds=seconds)).isoformat(),
            "model": "cloud",
            "provider": "vendor",
            "prompt_tokens": "3",
            "completion_tokens": 7,
            "spend": "1.2345675",
        } | values

    def metadata(source, subject):
        return {
            "spend_logs_metadata": {
                "ai_usage_source": source,
                "ai_usage_subject": subject,
            }
        }

    rows = [
        row(0, end_user="alice", metadata={"user_api_key_alias": "openwebui-backend"}),
        row(
            3600,
            end_user="alice",
            metadata={"spend_logs_metadata": {"ai_usage_source": "company_agent"}},
            spend=".000001",
        ),
        row(
            43200,
            api_key=DOCUMENT,
            metadata=json.dumps(metadata("official_document", "alice")),
            model="local",
            provider="ollama",
        ),
        row(
            44000,
            api_key="untrusted",
            metadata=metadata("official_document", "alice"),
            status="failed",
        ),
        row(
            44000.001,
            api_key=DOCUMENT,
            metadata=metadata("official_document", "unlinked-external"),
            model="🌱表單",
            spend="0.000001",
        ),
        row(45000, end_user="unlinked-external", request_id="unlinked-fixture"),
        row(45000, call_type="/models", request_id="server-fixture"),
        row(
            46000,
            end_user="bob",
            metadata={"user_api_key_alias": "company-ai-production-fixture"},
        ),
        row(46000, end_user="foreign", model="foreign-private", spend=9999),
        row(
            46000,
            api_key=DOCUMENT,
            metadata=metadata("official_document", "foreign"),
            model="foreign-document",
        ),
        row(
            47000,
            model="missing",
            metadata={"spend_logs_metadata": {"ai_usage_subject": "alice"}},
        ),
        row(86400, end_user="alice", model="next-midnight"),
    ]

    class Backend(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            path = urlsplit(self.path)
            if path.path == "/keys":
                data = {"keys": [jwk]}
            else:
                q = parse_qs(path.query)
                if (
                    path.path != "/spend/logs/v2"
                    or self.headers.get("Authorization") != "Bearer test-reader"
                    or q.get("sort_by") != ["startTime"]
                    or q.get("sort_order") != ["asc"]
                    or "end_user" in q
                ):
                    self.send_error(403)
                    return
                self.server.ledger_reads += 1
                a, b = [
                    datetime.strptime(q[k][0], "%Y-%m-%d %H:%M:%S").replace(
                        tzinfo=timezone.utc
                    )
                    for k in ("start_date", "end_date")
                ]
                capped = self.server.mode == "always" or (b - a > timedelta(hours=12))
                if self.server.mode == "malformed":
                    data = {"data": [{"end_user": "alice", "startTime": "invalid"}]}
                elif self.server.mode == "large":
                    data = {"data": [], "total_pages": 99}
                elif capped:
                    data = {"total_is_capped": True}
                else:
                    in_window = [
                        r
                        for r in rows
                        if a <= datetime.fromisoformat(r["startTime"]) <= b
                    ]
                    size = int(q["page_size"][0])
                    index = (int(q["page"][0]) - 1) * size
                    data = {
                        "data": in_window[index : index + size],
                        "total_pages": math.ceil(len(in_window) / size),
                    }
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps(data).encode())

    server = ThreadingHTTPServer(("127.0.0.1", 0), Backend)
    server.ledger_reads = 0
    server.mode = "complete"
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.server_close)
    stack.callback(server.shutdown)
    return server


def main():
    with ExitStack() as stack:
        scratch = Path(stack.enter_context(TemporaryDirectory(prefix="admin-ledger-")))
        pg = Path(subprocess.check_output(["pg_config", "--bindir"], text=True).strip())
        sock = scratch / "sock"
        sock.mkdir()
        password = f"fixture+@&:{uuid4().hex}"
        pwfile = scratch / "pg-password"
        pwfile.write_text(password + "\n")
        pwfile.chmod(0o600)
        subprocess.run(
            [
                pg / "initdb",
                "-D",
                scratch / "db",
                "-U",
                "fixture",
                "--auth-host=reject",
                "--auth-local=scram-sha-256",
                f"--pwfile={pwfile}",
                "--encoding=UTF8",
                "--no-locale",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        subprocess.run(
            [
                pg / "pg_ctl",
                "-D",
                scratch / "db",
                "-l",
                scratch / "pg.log",
                "-o",
                f"-c listen_addresses='' -k {sock} -p 15432",
                "-w",
                "start",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        stack.callback(
            subprocess.run,
            [pg / "pg_ctl", "-D", scratch / "db", "-m", "immediate", "stop"],
            stdout=subprocess.DEVNULL,
        )
        credential = quote(password, safe="")
        dsn = f"postgresql://fixture:{credential}@localhost:15432/postgres?host={sock}"
        # The deployed SQLAlchemy profile puts socket and port in the query and leaves the authority host empty.
        driver_dsn = f"postgresql+asyncpg://fixture:{credential}@/postgres?host={sock}&port=15432"
        tenant = uuid4()
        seed(dsn, tenant)
        signer = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        zone = ZoneInfo("Asia/Taipei")
        today = datetime.now(zone).date()
        start_of_day = datetime.combine(today, day_time.min, zone).astimezone(
            timezone.utc
        )
        backend = upstream(stack, signer, start_of_day)
        origin = f"http://127.0.0.1:{backend.server_port}"
        config = scratch / "empty.toml"
        config.write_text("[ai_usage]\n")
        env = {k: os.environ[k] for k in ("PATH", "HOME") if k in os.environ} | {
            "AI_GATEWAY_CONFIG": str(config),
            "PYTHONPATH": str(WORKSPACE.parent),
            "PYTHON_DOTENV_DISABLED": "1",
            "AI_USAGE_LITELLM_BASE_URL": origin,
            "LITELLM_USAGE_READER_KEY": "test-reader",
            "AI_USAGE_TIMEZONE": zone.key,
            "AI_USAGE_OIDC_ISSUER_URL": origin,
            "AI_USAGE_OIDC_JWKS_URL": origin + "/keys",
            "AI_USAGE_OIDC_AUDIENCE": "usage",
            "AI_USAGE_OFFICIAL_DOCUMENT_KEY_HASH": DOCUMENT,
            "AI_USAGE_GATEWAY_TENANT_ID": str(tenant),
            "AI_USAGE_LOG_PAGE_SIZE": "3",
            "AI_USAGE_MAX_LOG_PAGES": "12",
            "AI_USAGE_MAX_RANGE_DAYS": "7",
        }
        rp, pp = port(), port()
        rust = start(
            stack,
            [WORKSPACE / "target/debug/ai-usage"],
            env
            | {
                "AI_USAGE_ADMIN_DATABASE_URL": driver_dsn,
                "RUST_AI_USAGE_LISTEN": f"127.0.0.1:{rp}",
            },
        )
        py = start(
            stack,
            [
                sys.executable,
                "-m",
                "uvicorn",
                "examples.ai_usage.app:app",
                "--port",
                str(pp),
                "--log-level",
                "error",
            ],
            env
            | {
                "AI_USAGE_ADMIN_DATABASE_URL": driver_dsn
            },
        )
        ready(rp, rust)
        ready(pp, py)
        checks = 0

        def compare(path, sub="chief", status=200, code=None, same_reads=True):
            nonlocal checks
            now = int(time.time())
            claims = {
                "sub": sub,
                "iss": origin,
                "aud": "usage",
                "exp": now + 300,
                "iat": now,
                "role": "super_admin",
                "group_id": 3,
            }
            headers = {
                "Authorization": "Bearer "
                + jwt.encode(claims, signer, algorithm="RS256", headers={"kid": "test"})
            }

            def fetch(p):
                prior = backend.ledger_reads
                result = call(
                    f"http://127.0.0.1:{p}", "/v1/admin/usage/" + path, headers=headers
                )
                assert result[2]["cache-control"] == "no-store"
                return (*result[:2], backend.ledger_reads - prior)

            native, original = fetch(rp), fetch(pp)
            assert native[:2] == original[:2], (path, sub, native, original)
            assert native[0] == status, (path, native)
            if same_reads:
                assert native[2] == original[2], (path, native[2], original[2])
            if code:
                assert native[1]["detail"]["code"] == code, (path, native)
            if status in (403, 404, 422):
                assert native[2] == 0, (path, native)
            checks += 1
            return native[1]

        summary = compare("summary")
        assert summary["totals"]["requests"] == 9
        assert summary["coverage"]["unattributed_record_count"] == 5
        assert "foreign" not in json.dumps(summary)
        for person in ("chief", "managed"):
            for path in (
                "users",
                "users?page_size=2&page=2",
                "records",
                "records?page_size=1&page=2",
                "summary?source=official_document",
                "users?source=company_agent",
                "records?group_id=1",
                "summary?user_id=4",
                "records?user_id=4",
                "users?user_id=3&source=official_document",
            ):
                compare(path, person)
        for cat in (
            "",
            "document_service",
            "identity_not_linked",
            "missing_identity",
            "system_operation",
            "failed_request",
        ):
            compare("unattributed-records" + ("?category=" + cat if cat else ""))
        compare("unattributed-records?page_size=2&page=2")
        compare(
            "unattributed-records?group_id=1",
            "chief",
            403,
            "ai_usage_unattributed_forbidden",
        )
        compare(
            "unattributed-records", "managed", 403, "ai_usage_unattributed_forbidden"
        )
        compare("summary?group_id=2", "managed", 403, "ai_usage_scope_forbidden")
        compare("summary?user_id=5", "managed", 404, "ai_usage_selection_not_found")
        compare("summary?user_id=6", "chief", 404, "ai_usage_selection_not_found")
        compare("summary?group_id=3", "chief", 404, "ai_usage_selection_not_found")
        compare("summary", "alice", 403, "ai_usage_admin_required")
        compare("summary", "missing", 403, "ai_usage_account_unavailable")
        compare("users?source=invalid", "chief", 422)
        compare("records?page_size=101", "chief", 422)
        compare("records?page=0", "chief", 422)
        compare("summary?user_id=0", "chief", 422)
        yesterday = today - timedelta(days=1)
        compare(f"users?start_date={yesterday}&end_date={today}")
        compare(
            f"summary?start_date={today}",
            status=422,
            code="ai_usage_date_range_required",
        )
        compare(
            f"summary?start_date={today}&end_date={yesterday}",
            status=422,
            code="ai_usage_invalid_date_range",
        )
        compare(
            f"summary?start_date={today}&end_date={today + timedelta(days=1)}",
            status=422,
            code="ai_usage_future_date_not_allowed",
        )
        compare(
            f"summary?start_date={today - timedelta(days=10)}&end_date={today}",
            status=422,
            code="ai_usage_date_range_too_long",
        )
        backend.mode = "always"
        compare("summary", status=503, code="ai_usage_data_incomplete")
        backend.mode = "large"
        compare("summary", status=503, code="ai_usage_data_incomplete")
        backend.mode = "malformed"
        compare("summary", status=503, code="ai_usage_upstream_unavailable")
        print(
            f"{checks} Rust/Python admin API comparisons passed, including scoped directory, capped-range requests and trusted accounting."
        )


if __name__ == "__main__":
    main()
