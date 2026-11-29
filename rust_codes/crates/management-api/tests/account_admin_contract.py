"""Real HTTP contracts for both local-password and externally managed administrators."""

import base64
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import subprocess
import threading
import time
from urllib.parse import parse_qs, urlsplit


def local_accounts(request, root_token, admin, member, psql, tenant):
    def db(sql):
        return subprocess.check_output([*psql, "-c", sql], text=True).strip()

    profile = {"family_name": "Tester", "given_name": "Dev", "email": "Dev@Example.org"}
    form = {
        "username": "local-managed",
        "password": "local-fixture-1",
        "group_id": None,
        "profile": profile,
    }
    post = lambda status, token=admin, payload=form: request(
        "POST", "/add_user", status, token, payload
    )
    post(401, None)
    post(403, member)
    post(403, payload={**form, "role": "admin"})
    post(403, payload={**form, "group_id": 2})
    post(403, payload={**form, "username": "changdar"})
    post(400, payload={**form, "password": "short"})
    new = post(200)
    user_id = new["id"]
    assert new["profile"]["email"] == "dev@example.org" and new["group_id"] == 1
    post(400)
    assert (
        db(
            f"SELECT is_enabled FROM site_notification_preferences WHERE user_id={user_id}"
        )
        == "t"
    )

    def edit(path, status, fields, token=admin):
        return request("PUT", "/" + path, status, token, {"user_id": user_id, **fields})

    edit(
        "update_username",
        200,
        {"old_username": "local-managed", "new_username": "renamed-test"},
    )
    edit("update_username_id", 403, {"new_username": "ChangDar"})
    edit("update_username_id", 200, {"new_username": "managed-again"})
    edit(
        "admin_update_password",
        200,
        {"username": "managed-again", "new_password": "new-fixture-1"},
    )
    edit("admin_update_password_userid", 400, {"new_password": "short"})
    edit("admin_update_password_userid", 200, {"new_password": "new-fixture-2"})
    login = lambda code: request(
        "POST",
        "/login",
        code,
        payload={"identifier": "managed-again", "password": "new-fixture-2"},
    )
    login(200)
    edit("set_user_status", 200, {"status": "suspended"})
    assert db(f"SELECT status FROM users WHERE id={user_id}") == "suspended"
    edit("set_user_status", 200, {"status": "active"})
    edit(
        "update_user_profile",
        200,
        {"mobile_number": "+12025550088", "family_name": "Changed"},
    )
    edit("update_user_group", 403, {"new_group_id": 2})
    edit("update_user_group", 200, {"new_group_id": 2}, root_token)
    edit("update_user_role", 403, {"new_role": "user"})
    edit("update_user_role", 200, {"new_role": "admin"}, root_token)
    edit("update_user_group", 200, {"new_group_id": 1}, root_token)
    edit("update_user_profile", 403, {"given_name": "forbidden"})
    request("DELETE", "/delete_user", 403, admin, {"user_id": user_id})
    request("DELETE", "/delete_user", 200, root_token, {"user_id": user_id})
    request("DELETE", "/delete_user", 404, root_token, {"user_id": user_id})
    request("DELETE", "/delete_user", 403, root_token, {"user_id": 1})
    # Create reviewable rows in two tenants, including an immutable latest consent.
    other = db(f"SELECT id FROM tenants WHERE id <> '{tenant}' LIMIT 1")

    def pending(username, owner):
        return int(
            db(
                f"INSERT INTO users(username,password_hash,role,tenant_id,status,email_verified_at) VALUES('{username}','never','user','{owner}','pending_admin_approval',now()) RETURNING id"
            ).splitlines()[0]
        )

    first = pending("pending-first", tenant)
    second = pending("pending-second", tenant)
    foreign = pending("pending-other", other)
    db(
        f"INSERT INTO user_consents(user_id,terms_version,privacy_version,notification_consent) VALUES({first},'v1','p1',true),({first},'v2','p2',false)"
    )
    page = request("GET", "/list_pending_users?page_size=1", 200, admin)
    assert (
        page["next_cursor"] == first
        and page["items"][0]["terms_version"] == "v2"
        and page["items"][0]["provider"] == "password"
    )
    page = request("GET", f"/list_pending_users?cursor={first}", 200, admin)
    assert [u["id"] for u in page["items"]] == [second] and page["next_cursor"] is None
    request(
        "PATCH",
        f"/admin/users/{foreign}/approval",
        403,
        admin,
        {"decision": "rejected"},
    )
    request(
        "PUT", "/approve_user_signup", 403, admin, {"user_id": first, "group_id": 2}
    )
    approved = request("PUT", "/approve_user_signup", 200, admin, {"user_id": first})
    assert approved["group_id"] == 1 and approved["status"] == "active"
    request("PUT", "/approve_user_signup", 400, admin, {"user_id": first})
    rejected = request(
        "PATCH", f"/admin/users/{second}/approval", 200, admin, {"decision": "rejected"}
    )
    assert rejected["group_id"] is None and rejected["status"] == "rejected"


def b64(v):
    return base64.urlsafe_b64encode(v).decode().rstrip("=")


class Registrar(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, code, body=None, headers=None):
        data = json.dumps(body).encode() if body is not None else b""
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(data)

    def handle_admin(self):
        if self.headers.get("Authorization") != "Bearer test-service-token":
            self.reply(403)
            return
        store = self.server.users
        path = urlsplit(self.path).path
        assert path.startswith("/admin/realms/test-realm/users")
        tail = path.removeprefix("/admin/realms/test-realm/users").strip("/").split("/")
        record = store.get(tail[0])
        size = int(self.headers.get("Content-Length", 0))
        data = json.loads(self.rfile.read(size)) if size else {}
        if self.command == "GET":
            q = parse_qs(urlsplit(self.path).query)
            assert q["exact"] == ["true"]
            self.reply(
                200,
                [
                    {"id": k, "username": v["username"]}
                    for k, v in store.items()
                    if v["username"] == q["username"][0]
                ],
            )
        elif self.command == "POST":
            subject = "sub-" + data["username"]
            if subject in store:
                self.reply(409)
                return
            store[subject] = data
            self.reply(201, headers={"Location": path + "/" + subject})
        elif self.command == "DELETE":
            store.pop(tail[0], None)
            self.reply(204)
        elif record is None:
            self.reply(404)
        elif tail[1:] == ["reset-password"]:
            if data["value"] == "fixture-unavailable":
                self.reply(503)
                return
            assert data["type"] == "password"
            record["temporary"] = data["temporary"]
            self.reply(204)
        else:
            record.update(data)
            self.reply(204)

    def do_GET(self):
        if self.path == "/keys":
            self.reply(200, {"keys": [self.server.jwk]})
        else:
            self.handle_admin()

    def do_POST(self):
        if self.path == "/realms/test-realm/protocol/openid-connect/token":
            form = parse_qs(
                self.rfile.read(int(self.headers["Content-Length"])).decode()
            )
            correct = {
                "client_id": ["test-linker"],
                "client_secret": ["test-linker-secret"],
                "grant_type": ["client_credentials"],
            }
            self.reply(
                200, {"access_token": "test-service-token"}
            ) if form == correct else self.reply(403)
        else:
            self.handle_admin()

    do_DELETE = do_PUT = handle_admin


def external_accounts(
    stack, root, env, binary, log, http_port, request, psql, process, wait_for
):
    server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Registrar))
    base = f"http://127.0.0.1:{server.server_port}"
    issuer = base + "/realms/test-realm"
    key = root / "ephemeral.pem"
    subprocess.run(
        ["openssl", "genrsa", "-out", key, "2048"],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    encoded = (
        subprocess.check_output(
            ["openssl", "rsa", "-in", key, "-modulus", "-noout"], text=True
        )
        .strip()
        .split("=", 1)[1]
    )
    server.jwk = {
        "kty": "RSA",
        "kid": "fixture",
        "use": "sig",
        "alg": "RS256",
        "e": "AQAB",
        "n": b64(bytes.fromhex(encoded)),
    }
    server.users = {}
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)

    def token(subject):
        at = int(time.time())
        claims = {
            "iat": at,
            "exp": at + 300,
            "iss": issuer,
            "aud": "fixture-api",
            "sub": subject,
        }
        data = ".".join(
            b64(json.dumps(piece, separators=(",", ":")).encode())
            for piece in ({"alg": "RS256", "kid": "fixture"}, claims)
        )
        sig = subprocess.check_output(
            ["openssl", "dgst", "-sha256", "-sign", key], input=data.encode()
        )
        return data + "." + b64(sig)

    def db(sql):
        return subprocess.check_output([*psql, "-c", sql], text=True).strip()

    db(
        "INSERT INTO user_identities(user_id,provider,provider_user_id,email_verified,updated_at) VALUES(1,'keycloak','fixture-super',true,now())"
    )
    auth_env = {
        **env,
        "OIDC_ENABLED": "true",
        "OIDC_PASSWORDS_MANAGED_EXTERNALLY": "true",
        "OIDC_ACCOUNT_URL": "https://fixture.invalid/account",
        "OIDC_ISSUER_URL": issuer,
        "OIDC_JWKS_URL": base + "/keys",
        "OIDC_AUDIENCE": "fixture-api",
        "KEYCLOAK_REALM": "test-realm",
        "KEYCLOAK_ADMIN_BASE_URL": base,
        "KEYCLOAK_USER_LINKER_CLIENT_ID": "test-linker",
        "KEYCLOAK_USER_LINKER_CLIENT_SECRET": "test-linker-secret",
    }
    wait_for(http_port, stack.enter_context(process([binary], auth_env, log)))
    admin = token("fixture-super")
    form = {
        "username": "external-test",
        "password": "external-credential",
        "group_id": 1,
        "force_password_change": False,
        "profile": {
            "given_name": "External",
            "family_name": "Tester",
            "email": "external@example.org",
        },
    }
    request("POST", "/add_user", 401, token("no-such-user"), form)
    request("POST", "/add_user", 400, admin, {**form, "profile": None})
    failed = {**form, "username": "external-fail", "password": "fixture-unavailable"}
    request("POST", "/add_user", 500, admin, failed)
    assert (
        "sub-external-fail" not in server.users
        and db("SELECT count(*) FROM users WHERE username='external-fail'") == "0"
    )
    account = request("POST", "/add_user", 200, admin, form)
    uid = account["id"]
    sub = "sub-external-test"
    assert (
        server.users[sub]["temporary"] is False
        and server.users[sub]["emailVerified"] is True
    )
    assert (
        db(f"SELECT password_hash FROM users WHERE id={uid}")
        == "oauth_disabled:keycloak-managed"
    )
    assert (
        db(f"SELECT provider_user_id FROM user_identities WHERE user_id={uid}") == sub
    )
    request(
        "PUT",
        "/admin_update_password_userid",
        200,
        admin,
        {"user_id": uid, "new_password": "changed-fixture"},
    )
    assert server.users[sub]["temporary"] is True
    db(f"DELETE FROM user_identities WHERE user_id={uid}")
    request(
        "PUT",
        "/update_username_id",
        200,
        admin,
        {"user_id": uid, "new_username": "external-renamed"},
    )
    assert (
        server.users[sub]["username"] == "external-renamed"
        and db(f"SELECT provider_user_id FROM user_identities WHERE user_id={uid}")
        == sub
    )
    request(
        "PUT",
        "/update_user_profile",
        200,
        admin,
        {"user_id": uid, "given_name": "New", "mobile_number": "+12025550145"},
    )
    assert (
        server.users[sub]["firstName"] == "New"
        and "mobile_number" not in server.users[sub]
    )
    request(
        "PUT", "/set_user_status", 200, admin, {"user_id": uid, "status": "suspended"}
    )
    assert server.users[sub]["enabled"] is False
    request("DELETE", "/delete_user", 200, admin, {"user_id": uid})
    assert (
        sub not in server.users
        and db(f"SELECT count(*) FROM users WHERE id={uid}") == "0"
    )
