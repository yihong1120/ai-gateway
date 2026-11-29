"""Exercise the six browser routes with real encrypted WebUI sessions and loopback upstreams."""

import base64
import contextlib
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import parse_qs
import urllib.error
import urllib.request
from uuid import uuid4

import psycopg
from cryptography.fernet import Fernet


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def handle_request(self):
        n = int(self.headers.get("Content-Length", 0))
        body = self.rfile.read(n)
        code, data = self.server.dispatch(self.command, self.path, self.headers, body)
        buf = json.dumps(data).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(buf)))
        self.end_headers()
        self.wfile.write(buf)

    do_GET = do_POST = do_DELETE = do_PATCH = do_PUT = handle_request


def http(stack, dispatch, tls=None):
    server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Handler))
    server.dispatch = dispatch
    if tls:
        server.socket = tls.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    return f"{'https' if tls else 'http'}://127.0.0.1:{server.server_port}"


def certs(root):
    def openssl(*args):
        subprocess.run(
            ["openssl", *args],
            cwd=root,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=True,
        )

    openssl(
        "req",
        "-new",
        "-x509",
        "-nodes",
        "-newkey",
        "rsa:2048",
        "-days",
        "1",
        "-subj",
        "/CN=fixture CA",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-keyout",
        "ca.key",
        "-out",
        "ca.pem",
    )
    openssl(
        "req",
        "-new",
        "-nodes",
        "-newkey",
        "rsa:2048",
        "-subj",
        "/CN=fixture",
        "-keyout",
        "leaf.key",
        "-out",
        "leaf.csr",
    )
    (root / "ext").write_text(
        "basicConstraints=CA:FALSE\nsubjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n"
    )
    openssl(
        "x509",
        "-req",
        "-in",
        "leaf.csr",
        "-CA",
        "ca.pem",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-days",
        "1",
        "-extfile",
        "ext",
        "-out",
        "leaf.pem",
    )
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(root / "leaf.pem", root / "leaf.key")
    return ctx


def run(binary):
    pg = Path(subprocess.check_output(["pg_config", "--bindir"], text=True).strip())
    with tempfile.TemporaryDirectory() as scratch, contextlib.ExitStack() as stack:
        root = Path(scratch)
        sock = root / "sock"
        sock.mkdir()
        subprocess.run(
            [
                pg / "initdb",
                "-D",
                root / "db",
                "-U",
                "fixture",
                "--auth-local=trust",
                "--auth-host=reject",
                "--encoding=UTF8",
                "--no-locale",
            ],
            stdout=subprocess.DEVNULL,
            check=True,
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
            stdout=subprocess.DEVNULL,
            check=True,
        )
        stack.callback(
            subprocess.run,
            [pg / "pg_ctl", "-D", root / "db", "-m", "immediate", "stop"],
            stdout=subprocess.DEVNULL,
        )
        dsn = f"postgresql://fixture@localhost:15432/postgres?host={sock}"
        db = stack.enter_context(psycopg.connect(dsn, autocommit=True))
        db.execute(
            "CREATE TABLE \"user\"(id text PRIMARY KEY,email text UNIQUE,role text,name text CHECK(name<>'fixture-fail'),profile_image_url text,oauth json,variables json,created_at bigint,updated_at bigint,last_active_at bigint)"
        )
        db.execute(
            "CREATE TABLE auth(id text PRIMARY KEY,email text,password text,active bool,session_stamp text,mfa json)"
        )
        db.execute(
            "CREATE TABLE oauth_session(id text PRIMARY KEY,user_id text,provider text,token text,updated_at bigint,expires_at bigint)"
        )
        secret = "synthetic encryption key"
        cipher = Fernet(
            base64.urlsafe_b64encode(hashlib.sha256(secret.encode()).digest())
        )
        names = {k: str(uuid4()) for k in ("admin", "employee")}
        stamp = "start"
        for i, (name, uid) in enumerate(names.items()):
            db.execute(
                'INSERT INTO "user"(id,email,name,role,oauth,created_at) VALUES(%s,%s,%s,%s,%s,%s)',
                (
                    uid,
                    name + "@example.org",
                    name,
                    "admin" if name == "admin" else "user",
                    json.dumps({"oidc": {"sub": "sub-" + name}}),
                    i,
                ),
            )
            db.execute(
                "INSERT INTO auth(id,session_stamp,mfa) VALUES(%s,%s,%s)",
                (
                    uid,
                    stamp,
                    json.dumps(
                        {
                            "revision": "old",
                            "login_challenge": {"test": True},
                            "enrolled": True,
                        }
                    ),
                ),
            )
            state = {"access_token": "old-" + name, "refresh_token": "refresh-" + name}
            db.execute(
                "INSERT INTO oauth_session VALUES(%s,%s,%s,%s,0,%s)",
                (
                    "sid-" + name,
                    uid,
                    "oidc",
                    cipher.encrypt(json.dumps(state).encode()).decode(),
                    int(time.time()) + (10 if name == "admin" else 900),
                ),
            )
        canonical_calls = []

        def provider(method, path, h, body):
            assert path.startswith(
                "/keycloak/realms/visionnaire/protocol/openid-connect/"
            )
            if path.endswith("userinfo"):
                key = h["Authorization"].removeprefix("Bearer ")
                if key == "wrong-proof":
                    return 200, {"sub": "sub-wrong"}
                name = key.rsplit("-", 1)[-1]
                if name in names:
                    return 200, {"sub": "sub-" + name, "preferred_username": name}
                return 401, {}
            form = parse_qs(body.decode())
            assert form["client_id"] == ["webui"] and form["client_secret"] == [
                "fixture-secret"
            ]
            if form["grant_type"] == ["refresh_token"] and form["refresh_token"] == [
                "refresh-admin"
            ]:
                return 200, {
                    "access_token": "fresh-admin",
                    "refresh_token": "new-refresh-admin",
                    "expires_in": 900,
                }
            if form["grant_type"] == ["password"]:
                return {
                    "right": (200, {"access_token": "proof-" + form["username"][0]}),
                    "mismatch": (200, {"access_token": "wrong-proof"}),
                }.get(form["password"][0], (400, {"error": "invalid_grant"}))
            return 400, {}

        def canonical(method, path, h, body):
            token = h.get("Authorization")
            assert token in ("Bearer fresh-admin", "Bearer old-employee")
            value = json.loads(body) if body else None
            canonical_calls.append((method, path, value))
            if method == "POST":
                return 201, {
                    "keycloak_subject": "sub-" + value["username"],
                    "user": {"id": 9},
                }
            if path.endswith("/me/password") and value["new_password"] == "weak":
                return 400, {"detail": "keycloak_password_policy_rejected"}
            return 200, {"done": True}

        def host(method, path, h, body):
            cookie = h.get("Cookie", "")
            name = cookie.split(";")[0].removeprefix("token=")
            uid = names.get(name)
            if not uid:
                return 401, {}
            check = db.execute(
                "SELECT session_stamp FROM auth WHERE id=%s", (uid,)
            ).fetchone()
            if not check or check[0] != stamp:
                return 401, {}
            if path == "/api/v1/auths/":
                return 200, {"id": uid, "role": "admin" if name == "admin" else "user"}
            if method == "DELETE" and name == "admin":
                target = path.rsplit("/", 1)[-1]
                db.execute("DELETE FROM auth WHERE id=%s", (target,))
                db.execute('DELETE FROM "user" WHERE id=%s', (target,))
                return 200, True
            return 404, {}

        provider_origin = http(stack, provider, certs(root))
        canonical_origin = http(stack, canonical)
        host_origin = http(stack, host)
        redis_port = port()
        redis = subprocess.Popen(
            [
                "redis-server",
                "--port",
                str(redis_port),
                "--bind",
                "127.0.0.1",
                "--save",
                "",
                "--appendonly",
                "no",
                "--dir",
                scratch,
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        stack.callback(lambda: (redis.terminate(), redis.wait(timeout=5)))
        listen = port()
        base = f"http://127.0.0.1:{listen}"
        env = {
            "PATH": os.environ["PATH"],
            "HOME": scratch,
            "DATABASE_URL": dsn,
            "RUST_WEBUI_IDENTITY_LISTEN": f"127.0.0.1:{listen}",
            "WEBUI_URL": "https://work.example",
            "OPENID_PROVIDER_URL": provider_origin
            + "/keycloak/realms/visionnaire/.well-known/openid-configuration",
            "OAUTH_CLIENT_ID": "webui",
            "OAUTH_CLIENT_SECRET": "fixture-secret",
            "SSL_CERT_FILE": str(root / "ca.pem"),
            "WEBUI_SECRET_KEY": secret,
            "RUST_VISIONNAIRE_IDENTITY_BASE": canonical_origin,
            "COMPANY_AGENT_WEBUI_URL": host_origin,
            "REDIS_URL": f"redis://127.0.0.1:{redis_port}/0",
        }
        proc = subprocess.Popen([binary], env=env)
        stack.callback(lambda: (proc.terminate(), proc.wait(timeout=5)))
        for _ in range(100):
            if proc.poll() is not None:
                raise RuntimeError("service did not start")
            try:
                socket.create_connection(("127.0.0.1", listen), timeout=0.2).close()
                break
            except OSError:
                time.sleep(0.02)

        class NoRedirect(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, *_):
                return None

        opener = urllib.request.build_opener(NoRedirect)

        def call(
            method,
            path,
            status,
            user=None,
            body=None,
            sid=None,
            origin="https://work.example",
        ):
            headers = {"origin": origin, "content-type": "application/json"}
            if user:
                headers["cookie"] = f"token={user}; oauth_session_id=sid-{sid or user}"
            req = urllib.request.Request(
                base + path,
                headers=headers,
                data=json.dumps(body).encode() if body is not None else None,
                method=method,
            )
            try:
                res = opener.open(req, timeout=6)
            except urllib.error.HTTPError as e:
                res = e
            with res:
                data = res.read()
                assert res.status == status, (method, path, res.status, data)
                assert (
                    res.headers["cache-control"] == "no-store"
                    and res.headers["referrer-policy"] == "no-referrer"
                )
                if res.status == 303:
                    return res.headers["location"]
                return json.loads(data)

        call("GET", "/connections/identity", 401)
        assert call("GET", "/connections/identity", 200, "employee")["admin"] is False
        assert (
            call("GET", "/connections/users", 303, "admin")
            == provider_origin + "/users"
        )
        call("GET", "/connections/users", 403, "employee")
        form = {
            "username": "user-new",
            "name": "new",
            "password": "fixture-password",
            "email": "NEW@Example.org",
            "group_id": 1,
        }
        call("POST", "/api/v1/auths/add", 403, "employee", form)
        call(
            "POST",
            "/api/v1/auths/add",
            403,
            "admin",
            form,
            origin="https://wrong.example",
        )
        call("POST", "/api/v1/auths/add", 401, "admin", form, sid="employee")
        assert canonical_calls == []
        user = call("POST", "/api/v1/auths/add", 200, "admin", form)
        assert (
            user["email"] == "new@example.org"
            and user["role"] == "user"
            and user["oauth"]["oidc"]["sub"] == "sub-user-new"
        )
        fresh = cipher.decrypt(
            db.execute("SELECT token FROM oauth_session WHERE id='sid-admin'")
            .fetchone()[0]
            .encode()
        )
        assert json.loads(fresh)["refresh_token"] == "new-refresh-admin"
        call("POST", "/api/v1/auths/add", 409, "admin", form)
        call(
            "POST",
            "/api/v1/auths/add",
            500,
            "admin",
            {
                **form,
                "name": "fixture-fail",
                "username": "failed",
                "email": "other@example.org",
            },
        )
        assert canonical_calls[-1][:2] == ("DELETE", "/internal/openwebui/users/9")
        uid = user["id"]
        path = f"/api/v1/users/{uid}"
        call("POST", path + "/update", 403, "employee", {"role": "admin"})
        new = call(
            "POST",
            path + "/update",
            200,
            "admin",
            {
                "role": "user",
                "group_id": 2,
                "email": "New-2@example.org",
                "password": "ext-only",
            },
        )
        assert (
            new["email"] == "new-2@example.org"
            and canonical_calls[-1][2]["password"] == "ext-only"
        )
        assert (
            db.execute(
                "SELECT email,password FROM auth WHERE id=%s", (uid,)
            ).fetchone()[0]
            == "new-2@example.org"
        )
        call("DELETE", "/api/v1/users/" + names["admin"], 403, "admin")
        call("DELETE", path, 200, "admin")
        assert db.execute(
            "SELECT count(*) FROM auth WHERE id=%s", (uid,)
        ).fetchone() == (0,)
        pwd = "/api/v1/auths/update/password"
        for old, new, status in [
            ("bad", "valid", 400),
            ("mismatch", "valid", 403),
            ("right", "weak", 400),
            ("right", "new-fixture-password", 200),
        ]:
            res = call(
                "POST", pwd, status, "employee", {"password": old, "new_password": new}
            )
            if status == 200:
                assert res is True
        changed, mfa = db.execute(
            "SELECT session_stamp,mfa FROM auth WHERE id=%s", (names["employee"],)
        ).fetchone()
        assert (
            changed != stamp
            and mfa["enrolled"]
            and mfa["login_challenge"] is None
            and mfa["revision"] != "old"
        )
        call("GET", "/connections/identity", 401, "employee")
        print(
            "WebUI identity browser route, OAuth refresh, owner, administration, compensation and session revocation contracts passed"
        )


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve(strict=True))
