"""Exercise native HTTP entry points with disposable PostgreSQL, Redis and OIDC/LiteLLM fixtures."""

from __future__ import annotations
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
import base64
import hashlib
import hmac
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
import threading
import time
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit
from urllib.request import Request, build_opener, ProxyHandler
from uuid import uuid4

import browser_contracts
import management_routes
import jwt
import redis
from argon2 import PasswordHasher
from cryptography.fernet import Fernet
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec, ed25519, rsa
from sqlalchemy import create_engine, text
from sqlalchemy.orm import Session

WORKSPACE = Path(__file__).resolve().parents[1]
BINARY_DIR = Path(os.environ.get("GATEWAY_TEST_BIN_DIR", WORKSPACE / "target/debug"))
sys.path.insert(0, str(WORKSPACE.parent))
os.environ["PYTHON_DOTENV_DISABLED"] = "1"
from examples.identity.database import Base
from examples.identity.models import (
    AccountActionToken,
    Deployment,
    DeploymentEnrollmentCode,
    Tenant,
    User,
    UserProfile,
)
from examples.identity.models.legal import LegalDocument
from examples.identity.models.accounts import UserIdentity
from examples.ai_usage.config import UsageQuerySettings
from examples.ai_usage.services.litellm_usage import (
    LiteLLMUsageClient,
    build_daily_usage_response,
)


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def start(stack, args, env):
    proc = subprocess.Popen(args, env=env, stdout=subprocess.DEVNULL)

    def stop():
        proc.terminate()
        try:
            proc.wait(5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()

    stack.callback(stop)
    return proc


def ready(port_number, proc):
    for _ in range(200):
        if proc.poll() is not None:
            raise RuntimeError("isolated service exited during startup")
        try:
            with socket.create_connection(("127.0.0.1", port_number), timeout=0.1):
                return
        except OSError:
            time.sleep(0.025)
    raise RuntimeError("isolated service did not start")


def call(base, path, payload=None, headers=None):
    req = Request(
        base + path,
        data=json.dumps(payload).encode() if payload is not None else None,
        headers={"Content-Type": "application/json", **(headers or {})},
    )
    try:
        res = build_opener(ProxyHandler({})).open(req, timeout=10)
    except HTTPError as exc:
        res = exc
    with res:
        raw = res.read()
        return res.status, json.loads(raw) if raw else None, res.headers


def sha(text):
    return hashlib.sha256(text.encode()).hexdigest()


def management(base, db, cache, signer, cipher, deployment, tenant, pepper):
    code = "fixture-enrollment-123456"
    now = datetime.now(timezone.utc)
    with Session(db) as s, s.begin():
        s.add(Tenant(id=tenant, name="test tenant", status="active"))
        s.flush()
        s.add(
            Deployment(
                id=deployment,
                tenant_id=tenant,
                api_base_url="https://example.test/hazard/api",
                config_revision=1,
                status="active",
            )
        )
        s.flush()
        s.add(
            DeploymentEnrollmentCode(
                deployment_id=deployment,
                public_id=uuid4(),
                code_verifier_hash=hmac.digest(
                    pepper.encode(), code.encode(), "sha256"
                ).hex(),
                expires_at=now + timedelta(hours=1),
                created_by="fixture",
            )
        )
        s.add(
            User(
                id=1,
                username="reader",
                password_hash="unused",
                role="user",
                status="email_unverified",
                tenant_id=tenant,
            )
        )
        s.flush()
        s.add(
            UserProfile(
                user_id=1, given_name="A", family_name="B", email="test@example.org"
            )
        )
        for purpose, token in [
            ("verify_email", "verify-fixture"),
            ("reset_password", "reset-fixture"),
        ]:
            s.add(
                AccountActionToken(
                    token_hash=sha(token),
                    user_id=1,
                    purpose=purpose,
                    email="test@example.org",
                    expires_at=now + timedelta(hours=1),
                    delivery="sent",
                )
            )
        for kind in ("terms", "privacy", "ai_terms"):
            s.add(
                LegalDocument(
                    type=kind,
                    version="1",
                    title=kind,
                    content="zh",
                    locale="zh-TW",
                    effective_at=now - timedelta(hours=1),
                    is_active=True,
                )
            )
        s.add(
            LegalDocument(
                type="privacy",
                version="2",
                title="Privacy",
                content="en",
                locale="en",
                effective_at=now - timedelta(hours=1),
                is_active=True,
            )
        )
    status, data, _ = call(base, "/legal/documents?locale=en")
    assert (
        status == 200
        and data["privacy"]["content"] == "en"
        and data["terms"]["content"] == "zh"
    ), (status, data)
    status, data, headers = call(
        base, f"/deployment-registry/v1/deployments/{deployment}"
    )
    assert status == 200 and headers["x-request-id"], (status, data)
    assert data.pop("key_id") == "fixture-key"
    sig = base64.urlsafe_b64decode(data.pop("signature") + "==")
    signer.public_key().verify(
        sig, json.dumps(data, sort_keys=True, separators=(",", ":")).encode()
    )
    exchange = lambda _: call(
        base, "/deployment-registry/v1/enrollments/exchange", {"enrollment_code": code}
    )[0]
    with ThreadPoolExecutor(2) as workers:
        assert sorted(workers.map(exchange, range(2))) == [200, 410]
    assert call(base, "/auth/verify-email", {"token": "verify-fixture"})[:2] == (
        200,
        {
            "status": "pending_admin_approval",
            "code": "email_verified",
            "message": "Email verified successfully.",
        },
    )
    assert (
        call(base, "/auth/verify-email", {"token": "verify-fixture"})[1]["detail"][
            "code"
        ]
        == "token_used"
    )
    assert (
        call(base, "/password/reset", {"token": "reset-fixture", "new_password": "短"})[
            1
        ]["code"]
        == "password_too_short"
    )
    cache.set("construction-hazard-detection:user_cache:reader", "{}")
    reset = lambda _: call(
        base,
        "/password/reset",
        {"token": "reset-fixture", "new_password": "測試密碼長度夠八個字"},
    )[:2]
    with ThreadPoolExecutor(2) as workers:
        results = list(workers.map(reset, range(2)))
    assert sorted(c for c, _ in results) == [200, 400], results
    with Session(db) as s:
        assert PasswordHasher().verify(
            s.get(User, 1).password_hash, "測試密碼長度夠八個字"
        )
    assert not cache.exists("construction-hazard-detection:user_cache:reader")
    assert call(base, "/password/forgot", {"email": "absent@example.org"})[0] == 200
    assert call(base, "/password/forgot", {"email": "absent@example.org"})[0] == 429
    assert call(base, "/bff/auth/csrf")[0] == 401
    opaque = "fixture-cookie"
    record = {
        "auth_provider": "oidc",
        "oidc_session_mode": "online_sso_v1",
        "revoked": False,
        "access_expires_at": int(time.time()) + 1200,
        "access_token_encrypted": cipher.encrypt(b"fixture-access").decode(),
        "refresh_token_encrypted": cipher.encrypt(b"fixture-refresh").decode(),
        "user": {
            "id": 1,
            "username": "reader",
            "role": "user",
            "status": "active",
            "display_name": "A B",
            "group_id": None,
        },
        "feature_names": ["read"],
        "csrf_secret": "fixture-csrf",
        "deployment": {
            "deployment_id": str(deployment),
            "tenant_id": str(tenant),
            "config_revision": 1,
        },
    }
    key = "bff:session:" + sha(opaque)
    cache.set(key, json.dumps(record), ex=180)
    headers = {"Cookie": "__Host-vn_session=" + opaque}
    assert call(base, "/bff/auth/csrf", headers=headers)[1] == {
        "csrf_token": "fixture-csrf"
    }
    status, body, res = call(base, "/bff/auth/session", headers=headers)
    assert (
        status == 200
        and body["user"] == record["user"]
        and "HttpOnly" in res["set-cookie"]
        and "encrypted" not in str(body)
    )
    credentials = {"identifier": "reader", "password": "測試密碼長度夠八個字"}
    assert call(base, "/login", credentials)[0] == 403
    with Session(db) as s, s.begin():
        s.get(User, 1).status = "active"
    assert (
        call(base, "/login", credentials, {"Origin": "https://example.test"})[0] == 410
    )
    assert (
        call(base, "/login", credentials | {"password": "wrong"})[1]["detail"][
            "remaining_attempts"
        ]
        == 4
    )
    status, pair, _ = call(base, "/login", credentials)
    assert status == 200, pair
    aud = f"construction-hazard-detection:deployment:{deployment}"
    access = jwt.decode(
        pair["access_token"],
        "interop-local-jwt-32-bytes-or-more",
        algorithms=["HS256"],
        audience=aud,
        issuer="https://example.test/hazard/api",
    )
    assert access["sub"] == "reader" and access["jti"] == access["subject"]["jti"]
    status, second, _ = call(base, "/refresh", {"refresh_token": pair["refresh_token"]})
    assert status == 200 and second["refresh_token"] != pair["refresh_token"], second
    assert call(base, "/refresh", {"refresh_token": pair["refresh_token"]})[0] == 401
    assert call(base, "/refresh", {"refresh_token": second["refresh_token"]})[0] == 401
    status, pair, _ = call(base, "/login", credentials)
    assert status == 200
    assert (
        call(
            base,
            "/logout",
            {"refresh_token": pair["refresh_token"]},
            {"Authorization": "Bearer " + pair["access_token"]},
        )[0]
        == 200
    )
    assert call(base, "/refresh", {"refresh_token": pair["refresh_token"]})[0] == 401
    browser_contracts.native(base, headers)
    with Session(db) as s, s.begin():
        s.get(Deployment, deployment).config_revision = 2
    assert (
        call(base, "/bff/auth/csrf", headers=headers)[1]["detail"]["code"]
        == "deployment_configuration_changed"
    )
    print(
        "Management HTTP passed: legal locale fallback, registry signature, concurrent enrollment/reset, verification replay, Redis revocation, rate limits and deployment-bound sessions."
    )


def usage(stack, env, db, dsn, tenant):
    signer = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    jwk = json.loads(jwt.algorithms.RSAAlgorithm.to_jwk(signer.public_key())) | {
        "kid": "test",
        "alg": "RS256",
        "use": "sig",
    }
    stamp = datetime.now(timezone.utc).isoformat()
    rows = [
        {
            "end_user": "reader",
            "model": "test-cloud",
            "provider": "vendor",
            "startTime": stamp,
            "spend": "0.0123456",
            "prompt_tokens": 5,
            "completion_tokens": 2,
        },
        {"end_user": "other", "model": "foreign", "startTime": stamp, "spend": 999},
        {
            "end_user": "reader",
            "model": "test-local",
            "provider": "ollama",
            "startTime": stamp,
            "spend": "0",
            "total_tokens": 9,
        },
    ]

    class Backend(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            parts = urlsplit(self.path)
            if parts.path == "/keys":
                data = {"keys": [jwk]}
            else:
                query = parse_qs(parts.query)
                if self.headers.get(
                    "Authorization"
                ) != "Bearer fixture-reader" or query.get("end_user") != ["reader"]:
                    self.send_error(403)
                    return
                data = {
                    "data": rows,
                    "total_pages": 1,
                    "total_is_capped": self.server.capped,
                }
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps(data).encode())

    server = ThreadingHTTPServer(("127.0.0.1", 0), Backend)
    server.capped = False
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.server_close)
    stack.callback(server.shutdown)
    upstream = f"http://127.0.0.1:{server.server_address[1]}"
    p = port()
    cfg = env | {
        "AI_USAGE_LITELLM_BASE_URL": upstream,
        "AI_USAGE_OIDC_ISSUER_URL": upstream,
        "AI_USAGE_OIDC_JWKS_URL": upstream + "/keys",
        "AI_USAGE_OIDC_AUDIENCE": "fixture-api",
        "LITELLM_USAGE_READER_KEY": "fixture-reader",
        "RUST_AI_USAGE_LISTEN": f"127.0.0.1:{p}",
        "AI_USAGE_ADMIN_DATABASE_URL": dsn,
        "AI_USAGE_TIMEZONE": "Asia/Taipei",
        "AI_USAGE_GATEWAY_TENANT_ID": str(tenant),
    }
    proc = start(stack, [BINARY_DIR / "ai-usage"], cfg)
    ready(p, proc)
    base = f"http://127.0.0.1:{p}"
    claims = {
        "iss": upstream,
        "aud": "fixture-api",
        "sub": "reader",
        "iat": int(time.time()),
        "exp": int(time.time()) + 150,
    }

    def auth(payload):
        return {
            "Authorization": "Bearer "
            + jwt.encode(payload, signer, algorithm="RS256", headers={"kid": "test"})
        }

    path = "/v1/me/usage/daily?record_limit=1"
    assert call(base, path)[0] == 401
    assert call(base, path, headers=auth(claims | {"aud": "elsewhere"}))[0] == 401
    status, data, headers = call(base, path, headers=auth(claims))
    assert status == 200 and headers["Cache-Control"] == "no-store", (status, data)
    settings = UsageQuerySettings(
        litellm_base_url=upstream, litellm_reader_key="fixture"
    )
    window = LiteLLMUsageClient(settings, None).current_window()
    expected = build_daily_usage_response(
        settings=settings, window=window, rows=[rows[0], rows[2]], record_limit=1
    )
    assert data == expected.model_dump(mode="json"), (data, expected)
    server.capped = True
    assert call(base, path, headers=auth(claims))[1] == {
        "detail": {"code": "ai_usage_data_incomplete"}
    }
    assert call(base, "/v1/admin/usage/capabilities", headers=auth(claims))[0] == 403
    with Session(db) as s, s.begin():
        s.get(User, 1).status = "active"
        s.add(UserIdentity(user_id=1, provider="keycloak", provider_user_id="reader"))
    assert (
        call(base, "/v1/admin/usage/capabilities", headers=auth(claims))[1]["scope"]
        == "self"
    )
    assert call(base, "/v1/admin/usage/groups", headers=auth(claims))[0] == 403
    print(
        "Usage HTTP passed: signed JWKS, audience rejection, Python daily ledger equality, partial-page failure and directory authorization."
    )


def main():
    with ExitStack() as stack:
        root = Path(stack.enter_context(TemporaryDirectory(prefix="rust-gateway-")))
        env = {key: os.environ[key] for key in ("PATH", "HOME", "CARGO_TARGET_DIR") if key in os.environ}
        pg = Path(subprocess.check_output(["pg_config", "--bindir"], text=True).strip())
        sock = root / "socket"
        sock.mkdir()
        subprocess.run(
            [
                pg / "initdb",
                "-D",
                root / "db",
                "-U",
                "fixture",
                "--auth-host=reject",
                "--auth-local=trust",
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
                root / "db",
                "-l",
                root / "pg.log",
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
            [pg / "pg_ctl", "-D", root / "db", "-m", "immediate", "stop"],
            stdout=subprocess.DEVNULL,
        )
        dsn = f"postgresql://fixture@localhost:15432/postgres?host={sock}"
        db = create_engine(dsn.replace("postgresql://", "postgresql+psycopg://"))
        stack.callback(db.dispose)
        schema = BINARY_DIR / "identity-schema"
        schema_env = env | {"SQLALCHEMY_DATABASE_URI": dsn}
        with db.begin() as tx:
            Base.metadata.create_all(
                tx,
                tables=[
                    t
                    for t in Base.metadata.sorted_tables
                    if t is not AccountActionToken.__table__
                ],
            )
        assert (
            subprocess.run(
                [schema, "check"], env=schema_env, capture_output=True
            ).returncode
            != 0
        )

        def upgrade(_):
            return subprocess.run(
                [schema, "upgrade"], env=schema_env, capture_output=True
            ).returncode

        with ThreadPoolExecutor(2) as pool:
            assert list(pool.map(upgrade, range(2))) == [0, 0]
        assert (
            subprocess.run(
                [schema, "check"], env=schema_env, capture_output=True
            ).returncode
            == 0
        )
        rp = port()
        redis_pw = uuid4().hex
        r = start(
            stack,
            [
                "redis-server",
                "--bind",
                "127.0.0.1",
                "--port",
                str(rp),
                "--requirepass",
                redis_pw,
                "--save",
                "",
                "--appendonly",
                "no",
                "--dir",
                str(root),
            ],
            env,
        )
        ready(rp, r)
        cache = redis.Redis(host="127.0.0.1", port=rp, password=redis_pw)
        stack.callback(cache.close)
        signer = ed25519.Ed25519PrivateKey.generate()
        session_secret = "interop-fixture-secret"
        cipher = Fernet(
            base64.urlsafe_b64encode(hashlib.sha256(session_secret.encode()).digest())
        )
        deployment, tenant = uuid4(), uuid4()
        pepper = "test-only-pepper-" * 3
        listen = port()
        cfg = env | {
            "SQLALCHEMY_DATABASE_URI": dsn,
            "REDIS_PORT": str(rp),
            "REDIS_PASSWORD": redis_pw,
            "RUST_MANAGEMENT_LISTEN": f"127.0.0.1:{listen}",
            "DEPLOYMENT_REGISTRY_ED25519_PRIVATE_KEY": signer.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.PKCS8,
                serialization.NoEncryption(),
            ).decode(),
            "DEPLOYMENT_REGISTRY_KEY_ID": "fixture-key",
            "DEPLOYMENT_ENROLLMENT_CODE_PEPPER": pepper,
            "BFF_TOKEN_ENCRYPTION_KEY": session_secret,
            "JWT_SECRET_KEY": "interop-local-jwt-32-bytes-or-more",
            "HCAPTCHA_ENABLED": "false",
            "LOCAL_DEVELOPMENT_AUTH_ENABLED": "1",
            "LOCAL_DEVELOPMENT_DEPLOYMENT_ID": str(deployment),
        }
        with db.connect().execution_options(isolation_level="AUTOCOMMIT") as tx:
            tx.execute(text("CREATE DATABASE bootstrap_fixture"))
        empty_dsn = dsn.replace("/postgres?", "/bootstrap_fixture?")
        empty = create_engine(
            empty_dsn.replace("postgresql://", "postgresql+psycopg://")
        )
        stack.callback(empty.dispose)
        bootstrap_port = port()
        fresh = start(
            stack,
            [BINARY_DIR / "management-api"],
            cfg
            | {
                "SQLALCHEMY_DATABASE_URI": empty_dsn,
                "AUTO_CREATE_SCHEMA": "true",
                "RUST_MANAGEMENT_LISTEN": f"127.0.0.1:{bootstrap_port}",
            },
        )
        ready(bootstrap_port, fresh)
        with empty.begin() as tx:
            assert (
                tx.execute(
                    text("SELECT max(version) FROM identity_schema_migrations")
                ).scalar_one()
                == 1
            )
            assert (
                tx.execute(
                    text(
                        "SELECT count(*) FROM pg_constraint WHERE conrelid='account_action_tokens'::regclass AND contype='f'"
                    )
                ).scalar_one()
                > 0
            )
            tx.execute(
                text("INSERT INTO identity_schema_migrations(version) VALUES (2)")
            )
        assert (
            subprocess.run(
                [schema, "check"],
                env=env | {"SQLALCHEMY_DATABASE_URI": empty_dsn},
                capture_output=True,
            ).returncode
            != 0
        )
        server = browser_contracts.provider(stack)
        upstream = server.issuer
        cfg.update(
            BREVO_API_URL=upstream + "/smtp/email",
            BREVO_API_KEY="fixture-mail-token",
            MAIL_FROM="fixture@example.org",
        )
        proc = start(stack, [BINARY_DIR / "management-api"], cfg)
        ready(listen, proc)
        management_routes.check(f"http://127.0.0.1:{listen}")
        management(
            f"http://127.0.0.1:{listen}",
            db,
            cache,
            signer,
            cipher,
            deployment,
            tenant,
            pepper,
        )
        usage(stack, env, db, dsn, tenant)
        browser_contracts.signup_and_password(f"http://127.0.0.1:{listen}", server, db)
        apple_signing_key = ec.generate_private_key(ec.SECP256R1())
        social = cfg | {
            "PROVIDER_FIXTURE_ORIGIN": server.issuer,
            "PROVIDER_FIXTURE_GOOGLE": server.google,
            "PROVIDER_FIXTURE_APPLE": server.apple,
            "APPLE_PRIVATE_KEY": apple_signing_key.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.PKCS8,
                serialization.NoEncryption(),
            ).decode(),
            "RUST_MANAGEMENT_LISTEN": f"127.0.0.1:{port()}",
        }
        # Pass a fresh mock signer via its loopback HTTP interface; Rust pins the test-only JWKS.
        social.update(
            OIDC_ENABLED="true",
            OIDC_ISSUER_URL=upstream,
            OIDC_JWKS_URL=upstream + "/keys",
            OIDC_AUDIENCE="fixture-api",
            KEYCLOAK_ADMIN_BASE_URL=upstream,
            KEYCLOAK_REALM="fixture",
            KEYCLOAK_USER_LINKER_CLIENT_SECRET="fixture-linker-secret",
            LEGACY_PASSWORD_MIGRATION_ENABLED="true",
            NATIVE_SOCIAL_EXCHANGE_ENABLED="true",
            NATIVE_SOCIAL_EXCHANGE_SHARED_SECRET="test-broker-signing-secret-at-least-32-characters",
            BROKER_TEST_DRIVER=str(WORKSPACE / "tests/browser_contracts.py"),
            BROKER_TEST_PYTHON=sys.executable,
        )
        subprocess.run(
            [
                "cargo",
                "test",
                "--locked",
                "--manifest-path",
                WORKSPACE / "Cargo.toml",
                "-p",
                "management-api",
                "--bin",
                "management-api",
                "social_http_contract",
                "--",
                "--ignored",
            ],
            env=social,
            check=True,
        )
        web_port = port()
        config = cfg | {
            "OIDC_ENABLED": "true",
            "OIDC_PASSWORDS_MANAGED_EXTERNALLY": "true",
            "OIDC_ACCOUNT_URL": "https://identity.example.test/account",
            "OIDC_ISSUER_URL": upstream,
            "OIDC_JWKS_URL": upstream + "/keys",
            "OIDC_AUDIENCE": "fixture-api",
            "OIDC_WEB_CLIENT_ID": "fixture-web",
            "OIDC_WEB_CLIENT_SECRET": "secret",
            "OIDC_WEB_TOKEN_ENDPOINT": upstream + "/token",
            "OIDC_WEB_AUTHORIZATION_ENDPOINT": upstream + "/authorize",
            "OIDC_WEB_REDIRECT_URI": "https://example.test/bff/auth/oidc/callback",
            "OIDC_WEB_END_SESSION_ENDPOINT": upstream + "/logout",
            "OIDC_WEB_POST_LOGOUT_REDIRECT_URI": "https://example.test/",
            "CORS_ALLOWED_ORIGINS": "https://app.example.test",
            "BFF_AI_ACCESS_API_URL": upstream,
            "BFF_VIOLATIONS_API_URL": upstream + "/hazard/api/violations",
            "BFF_FILES_API_URL": upstream + "/hazard/api/file_manage",
            "BFF_COMPANY_AI_NETWORK_PROXY_KEY": "fixture-network-proof-at-least-32-characters",
            "RUST_MANAGEMENT_LISTEN": f"127.0.0.1:{web_port}",
        }
        web = start(stack, [BINARY_DIR / "management-api"], config)
        ready(web_port, web)
        browser_contracts.browser(f"http://127.0.0.1:{web_port}", server)
        print(
            "Identity migration, signup, delivery outcomes, password-change revocation and provider linking passed."
        )
        print(
            "Browser and native OAuth HTTP passed: PKCE, one-use callbacks and grants, refresh/revoke, proxy credential isolation, CSRF and logout."
        )


if __name__ == "__main__":
    main()
