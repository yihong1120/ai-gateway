"""Configuration for all services inside the disposable WebUI network namespace."""

from contextlib import contextmanager
from pathlib import Path
import hashlib
import json
import socket
import subprocess
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from uuid import uuid4


@contextmanager
def service_sections(web):
    import psycopg

    issuer = "https://127.0.0.1:1/realms/fixture"
    dsn = web["DATABASE_URL"]
    with psycopg.connect(dsn, autocommit=True) as db:
        db.execute("CREATE DATABASE identity_fixture")
    identity_db = dsn.replace("/postgres?", "/identity_fixture?")
    assert identity_db != dsn
    registry = Path(web["DATA_DIR"]) / "device-registry"
    registry.mkdir(mode=0o700)
    mcp = {
        "COMPANY_MCP_ENABLED": "true",
        "COMPANY_MCP_ORIGIN": "https://mcp.fixture.invalid",
        "COMPANY_MCP_ISSUER": issuer,
        "COMPANY_MCP_CLIENTS": "fixture",
        "COMPANY_MCP_ALLOWED_CIDRS": "127.0.0.1/32",
        "COMPANY_MCP_BACKEND_KEY": uuid4().hex + uuid4().hex,
    }
    web.update(
        mcp,
        OPENID_PROVIDER_URL=f"{issuer}/.well-known/openid-configuration",
        OAUTH_CLIENT_ID="fixture",
        OAUTH_SESSION_TOKEN_ENCRYPTION_KEY=uuid4().hex,
        COMPANY_MCP_INTROSPECTION_CLIENT="fixture",
        COMPANY_MCP_INTROSPECTION_SECRET=uuid4().hex,
    )
    sections = {
        "webui": web,
        "identity": {
            "SQLALCHEMY_DATABASE_URI": identity_db,
            "REDIS_HOST": "127.0.0.1",
            "REDIS_PORT": "16379",
            "AUTO_CREATE_SCHEMA": "true",
            "AUTHJWT_SECRET_KEY": uuid4().hex,
            "HCAPTCHA_ENABLED": "false",
            "DEPLOYMENT_ENROLLMENT_CODE_PEPPER": uuid4().hex,
        },
        "company_mcp": mcp,
        "ai_usage": {
            "AI_USAGE_OIDC_ISSUER_URL": issuer,
            "AI_USAGE_OIDC_JWKS_URL": f"{issuer}/protocol/openid-connect/certs",
            "AI_USAGE_OIDC_AUDIENCE": "fixture",
            "AI_USAGE_LITELLM_BASE_URL": "http://127.0.0.1:1",
            "LITELLM_USAGE_READER_KEY": uuid4().hex,
        },
        "company_ai_access": {
            "AI_ACCESS_DATABASE_URL": dsn,
            "AI_ACCESS_ORIGIN": "https://fixture.invalid",
            "AI_ACCESS_STATE_DIR": str(registry),
            "AI_ACCESS_ENVIRONMENT": "test",
            "AI_ACCESS_LITELLM_URL": "http://127.0.0.1:1",
            "AI_ACCESS_MASTER_KEY": uuid4().hex,
            "AI_ACCESS_MODELS": "fixture-model",
            "AI_ACCESS_INFERENCE_CIDRS": "127.0.0.1/32",
            "AI_ACCESS_ISSUER": issuer,
            "AI_ACCESS_REQUIRED_ROLES": "staff",
            "AI_ACCESS_ROLE_CLIENT_UUID": "fixture",
            "AI_ACCESS_DIRECTORY_CLIENT": "fixture",
            "AI_ACCESS_DIRECTORY_SECRET": uuid4().hex,
            "AI_ACCESS_BRIDGE_KEY": uuid4().hex,
        },
    }
    with subprocess.Popen(
        [
            "redis-server",
            "--bind",
            "127.0.0.1",
            "--port",
            "16379",
            "--save",
            "",
            "--appendonly",
            "no",
        ],
        stdout=subprocess.DEVNULL,
    ) as redis:
        try:
            for _ in range(100):
                if redis.poll() is not None:
                    raise RuntimeError("fixture Redis exited")
                try:
                    with socket.create_connection(("127.0.0.1", 16379), timeout=1):
                        break
                except ConnectionRefusedError:
                    time.sleep(0.05)
            else:
                raise TimeoutError("fixture Redis failed to start")
            yield sections
        finally:
            redis.terminate()
            redis.wait(timeout=10)


def verify_service_routes(config, group):
    import psycopg
    from company_mcp.tools import contract_digest

    # Check the actual worker's readiness lease after the private executor starts.
    contract = [
        1,
        config["COMPANY_MCP_ORIGIN"] + "/company-mcp",
        config["COMPANY_MCP_ISSUER"],
        config["COMPANY_MCP_CLIENTS"].split(","),
        contract_digest(),
    ]
    digest = hashlib.sha256(
        json.dumps(contract, ensure_ascii=False, separators=(",", ":")).encode()
    ).hexdigest()
    lease = hashlib.sha256(
        f"company_agent:rust_worker:mcp_analysis:{digest}".encode()
    ).digest()
    with psycopg.connect(config["DATABASE_URL"], autocommit=True) as db:
        deadline = time.monotonic() + 45
        while True:
            row = db.execute(
                "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype='advisory' AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND classid=%s AND objid=%s AND objsubid=1 AND granted)",
                (int.from_bytes(lease[:4], "big"), int.from_bytes(lease[4:8], "big")),
            ).fetchone()
            if row[0]:
                break
            assert group.poll() is None and time.monotonic() < deadline, (
                "MCP executor did not acquire its advertised lease"
            )
            time.sleep(0.1)

    children = Path(f"/proc/{group.pid}/task/{group.pid}/children").read_text().split()
    worker = next(
        Path("/proc") / pid
        for pid in children
        if (Path("/proc") / pid / "exe").resolve().name == "company-agent-worker"
    )
    worker_keys = {
        entry.split(b"=", 1)[0]
        for entry in (worker / "environ").read_bytes().split(b"\0")
    }
    assert (
        b"COMPANY_MCP_ISSUER" in worker_keys
        and b"COMPANY_MCP_INTROSPECTION_SECRET" not in worker_keys
        and b"COMPANY_MCP_BACKEND_KEY" not in worker_keys
    )

    def request(port, path, status=200, headers=None, data=None):
        query = Request(
            f"http://127.0.0.1:{port}{path}", headers=headers or {}, data=data
        )
        try:
            response = urlopen(query, timeout=5)
        except HTTPError as error:
            response = error
        with response:
            assert response.status == status, (port, path, response.status, status)
            return response.read()

    assert json.loads(request(18013, "/health")) == {
        "status": True,
        "environment": "test",
    }
    mcp_host = {"Host": "mcp.fixture.invalid"}
    metadata = json.loads(
        request(
            18090, "/.well-known/oauth-protected-resource/company-mcp", headers=mcp_host
        )
    )
    assert metadata["resource"] == "https://mcp.fixture.invalid/company-mcp"
    assert json.loads(request(18090, "/readyz")) == {"status": "ready"}
    request(18012, "/v1/me/usage/daily", 401)
    request(18083, "/connections/identity", 401)
    request(18091, "/agents/jobs", 401)
    request(
        18092, "/internal/company-mcp", 403, {"Content-Type": "application/json"}, b"{}"
    )
    assert (
        json.loads(request(18005, "/legal/documents", 404))["detail"]["code"]
        == "legal_documents_not_found"
    )
