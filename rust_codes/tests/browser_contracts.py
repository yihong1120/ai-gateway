"""Exercise the native browser and PKCE endpoints with a disposable identity provider."""

import base64
import hashlib
import json
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlencode, urlsplit
from urllib.request import build_opener, HTTPRedirectHandler, ProxyHandler, Request

import jwt
from cryptography.hazmat.primitives.asymmetric import rsa


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def request(
    base,
    path,
    *,
    method=None,
    headers=None,
    form=None,
    json_body=None,
    body=None,
    timeout=5,
):
    headers = (headers or {}).copy()
    if form is not None:
        body = urlencode(form).encode()
        headers["Content-Type"] = "application/x-www-form-urlencoded"
    if json_body is not None:
        body = json.dumps(json_body).encode()
        headers["Content-Type"] = "application/json"
    req = Request(base + path, method=method, data=body, headers=headers)
    try:
        response = build_opener(ProxyHandler({}), NoRedirect()).open(
            req, timeout=timeout
        )
    except HTTPError as exc:
        response = exc
    with response:
        return response.status, response.headers, response.read()


def challenge(verifier):
    return (
        base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest())
        .decode()
        .rstrip("=")
    )


def native(base, cookie):
    path = "/oauth/authorize"
    verifier = "abcd" * 16
    client = "visionnaire-android"
    redirect = "com.changdar.visionnaire:/oauth2redirect"
    params = dict(
        client_id=client,
        redirect_uri=redirect,
        response_type="code",
        state="app-state",
        code_challenge_method="S256",
        code_challenge=challenge(verifier),
    )

    def begin(**overrides):
        return request(base, path + "?" + urlencode(params | overrides), headers=cookie)

    assert begin(redirect_uri="https://unknown.test/")[0] == 400
    assert begin(code_challenge_method="plain")[0] == 400
    status, h, _ = begin()
    assert status == 302 and h["Location"].startswith(redirect + "?")
    query = parse_qs(urlsplit(h["Location"]).query)
    assert query["state"] == ["app-state"]
    exchange = dict(
        grant_type="authorization_code",
        client_id=client,
        redirect_uri=redirect,
        code=query["code"][0],
        code_verifier=verifier,
    )
    with ThreadPoolExecutor(2) as pool:
        results = list(
            pool.map(lambda _: request(base, "/oauth/token", form=exchange), range(2))
        )
    assert sorted(r[0] for r in results) == [200, 400]
    response = json.loads(next(body for status, _, body in results if status == 200))
    assert response["expires_in"] == 900 and response["token_type"] == "Bearer"
    auth = {"Authorization": "Bearer " + response["access_token"]}
    assert request(base, "/me", headers=auth)[0] == 200
    assert request(base, "/admin/capabilities", headers=auth)[0] == 403
    refresh = {
        "grant_type": "refresh_token",
        "client_id": client,
        "refresh_token": response["refresh_token"],
    }
    status, _, body = request(base, "/oauth/token", json_body=refresh)
    assert (
        status == 200 and json.loads(body)["refresh_token"] != refresh["refresh_token"]
    )
    assert (
        request(
            base,
            "/oauth/revoke",
            headers=auth,
            form={"token": json.loads(body)["refresh_token"]},
        )[0]
        == 204
    )
    assert request(base, "/me", headers=auth)[0] == 401
    status, h, _ = begin()
    exchange["code"] = parse_qs(urlsplit(h["Location"]).query)["code"][0]
    exchange["code_verifier"] = "other" * 10
    assert request(base, "/oauth/token", form=exchange)[0] == 400


def provider(stack):
    private = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    jwk = json.loads(jwt.algorithms.RSAAlgorithm.to_jwk(private.public_key())) | {
        "kid": "oidc-rsa",
        "alg": "RS256",
    }

    class Mock(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, value, status=200, etag=None):
            self.send_response(status)
            self.send_header("content-type", "application/json")
            if etag:
                self.send_header("etag", etag)
            self.end_headers()
            self.wfile.write(json.dumps(value).encode())

        def do_GET(self):
            if (
                self.path == "/admin/realms/fixture/users/reader/federated-identity"
                and self.headers["Authorization"] == "Bearer fixture-service-token"
            ):
                return self.reply(self.server.links)
            if self.path == "/keys":
                return self.reply({"keys": [jwk]})
            if self.path.startswith("/hazard/api/violations/") or self.path.startswith(
                "/hazard/api/file_manage/"
            ):
                path = urlsplit(self.path).path
                if path.endswith(
                    (
                        "/get_violation_image",
                        "/get_violation_thumbnail",
                        "/download/temp/a.b.c",
                    )
                ):
                    return self.reply(
                        {
                            "protected": self.headers.get("X-BFF-Request") == "1"
                            and self.headers.get("Authorization", "").startswith(
                                "Bearer ey"
                            )
                        }
                    )
                return self.reply(self.server.proxy_payload, etag='"fixture-original"')
            if self.path.startswith("/echo"):
                self.server.records.append(
                    dict((k.lower(), v) for k, v in self.headers.items())
                )
                return self.reply({"upstream": True})
            self.send_error(404)

        def do_POST(self):
            if self.path == "/realms/fixture/protocol/openid-connect/token":
                form = parse_qs(
                    self.rfile.read(int(self.headers["Content-Length"])).decode()
                )
                valid = form.get("grant_type") == ["client_credentials"] and form.get(
                    "client_secret"
                ) == ["fixture-linker-secret"]
                return self.reply(
                    {"access_token": "fixture-service-token"} if valid else {},
                    200 if valid else 400,
                )
            if (
                self.path
                == "/admin/realms/fixture/users/reader/federated-identity/google"
                and self.headers["Authorization"] == "Bearer fixture-service-token"
            ):
                self.server.links.append(
                    json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                )
                self.send_response(204)
                self.end_headers()
                return
            if self.path == "/apple/token":
                form = parse_qs(
                    self.rfile.read(int(self.headers["Content-Length"])).decode()
                )
                valid = form.get("code") == ["fixture-code"] and form.get(
                    "client_id"
                ) == ["social-app"]
                return self.reply(
                    {"id_token": self.server.apple} if valid else {},
                    200 if valid else 400,
                )
            if self.path == "/mint-test-claims":
                # This handler only exists in the isolated test provider.
                claims = json.loads(
                    self.rfile.read(int(self.headers["Content-Length"]))
                )
                return self.reply(self.server.signed(**claims))
            if self.path == "/smtp/email":
                self.server.mail.append(
                    json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                )
                return self.reply({}, self.server.mail_status)
            if self.path == "/hazard/api/file_manage/upload":
                size = int(self.headers["Content-Length"])
                remaining = size
                fingerprint = hashlib.sha256()
                while remaining:
                    part = self.rfile.read(min(262144, remaining))
                    if not part:
                        raise EOFError("incomplete upload")
                    fingerprint.update(part)
                    remaining -= len(part)
                self.server.uploads.append(
                    (
                        size,
                        fingerprint.hexdigest(),
                        self.headers.get("content-type"),
                        hashlib.sha256(
                            self.headers["Authorization"].encode()
                        ).hexdigest(),
                    )
                )
                return self.reply(
                    {"attempt": len(self.server.uploads)},
                    401 if len(self.server.uploads) == 1 else 200,
                )
            if self.path.startswith("/echo"):
                return self.do_GET()
            if self.path != "/token":
                return self.send_error(404)
            form = parse_qs(
                self.rfile.read(int(self.headers["Content-Length"])).decode()
            )
            if (
                self.headers.get("Authorization")
                != "Basic " + base64.b64encode(b"fixture-web:secret").decode()
            ):
                return self.reply({"error": "invalid_client"}, 401)
            if form.get("grant_type") == ["authorization_code"]:
                if self.server.pkce != challenge(form["code_verifier"][0]):
                    return self.reply({"error": "invalid_grant"}, 400)
            elif form.get("refresh_token") != ["provider-refresh"]:
                return self.reply({"error": "invalid_grant"}, 400)
            now = int(time.time())
            self.server.tokens += 1
            body = dict(
                iss=self.server.issuer,
                sub="reader",
                aud="fixture-api",
                iat=now,
                exp=now + 300,
                jti=str(self.server.tokens),
            )
            access = jwt.encode(
                body, private, algorithm="RS256", headers={"kid": "oidc-rsa"}
            )
            return self.reply(
                {
                    "access_token": access,
                    "refresh_token": "provider-refresh",
                    "token_type": "Bearer",
                }
            )

    server = ThreadingHTTPServer(("127.0.0.1", 0), Mock)
    server.issuer = "http://127.0.0.1:" + str(server.server_port)
    now = int(time.time())

    def signed(iss, sub, email, **fields):
        claims = dict(
            iss=iss,
            sub=sub,
            email=email,
            email_verified=True,
            aud="social-app",
            iat=now,
            exp=now + 600,
        )
        return jwt.encode(
            claims | fields, private, algorithm="RS256", headers={"kid": "oidc-rsa"}
        )

    server.signed = signed
    server.links = []
    server.google = signed(
        "accounts.google.com", "social-user", "social.fixture@example.org"
    )
    server.apple = signed(
        "https://appleid.apple.com",
        "apple-user",
        "relay@example.org",
        nonce="fixture-nonce",
    )
    server.records = []
    server.uploads = []
    server.tokens = 0
    server.mail = []
    server.mail_status = 200
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.server_close)
    stack.callback(server.shutdown)
    return server


def proxy_capabilities(base, server, headers):
    public = "https://example.test"
    media = "get_violation_image?image_path=fixture%2Fphoto.jpg"
    thumbnail = "get_violation_thumbnail?image_path=fixture%2Fphoto.jpg"
    root = public + "/bff/violations/"
    unchanged = {
        "image_url": "https://other.invalid/hazard/api/violations/" + media,
        "thumbnail_url": server.issuer + "/another/violations/" + thumbnail,
    }
    nested = {
        "image_url": server.issuer + "/hazard/api/violations/" + media + "#omit",
        "thumbnail_url": public + "/hazard/api/violations/" + thumbnail,
    }
    legacy = {"image_url": "/" + media, "thumbnail_url": public + "/" + thumbnail}
    server.proxy_payload = {
        "items": [nested, unchanged, legacy],
        "external_url": nested["image_url"],
    }
    status, response_headers, raw = request(
        base, "/bff/violations/list", headers=headers
    )
    result = json.loads(raw)
    expected = {"image_url": root + media, "thumbnail_url": root + thumbnail}
    assert status == 200 and "etag" not in response_headers
    assert result == {
        "items": [expected, unchanged, expected],
        "external_url": nested["image_url"],
    }, result

    def follow(absolute):
        status, _, body = request(base, absolute.removeprefix(public), headers=headers)
        assert status == 200 and json.loads(body) == {"protected": True}

    for rewritten in result["items"][0].values():
        follow(rewritten)
    server.proxy_payload = {"image_url": "https://other.invalid/" + media}
    status, response_headers, raw = request(
        base, "/bff/violations/list", headers=headers
    )
    assert status == 200 and raw == json.dumps(server.proxy_payload).encode()
    assert response_headers["etag"] == '"fixture-original"'
    valid_sources = (
        public + "/hazard/api/file_manage/download/temp/a.b.c",
        server.issuer + "/hazard/api/file_manage/download/temp/a.b.c",
        "/hazard/api/file_manage/download/temp/a.b.c",
        "/download/temp/a.b.c",
    )
    ignored_sources = (
        "https://other.invalid/hazard/api/file_manage/download/temp/a.b.c",
        server.issuer + "/different/file_manage/download/temp/a.b.c",
        public + "/hazard/api/file_manage/download/temp/a.b.c?next=bad",
    )
    for service in ("files", "file_manage"):
        route = "/bff/" + service
        for source in valid_sources:
            server.proxy_payload = {
                "temp_url": source,
                "download_url": "https://other.invalid/artifact",
            }
            status, response_headers, raw = request(
                base, route + "/versions/7/generate_temp_url", headers=headers
            )
            result = json.loads(raw)
            assert status == 200 and "etag" not in response_headers
            assert result == server.proxy_payload | {
                "temp_url": public + route + "/download/temp/a.b.c"
            }, result
            follow(result["temp_url"])
        for source in ignored_sources:
            server.proxy_payload = {
                "temp_url": source,
                "download_url": "/download/temp/a.b.c",
            }
            status, response_headers, raw = request(
                base, route + "/exports/7/generate_temp_url", headers=headers
            )
            assert status == 200 and response_headers["etag"] == '"fixture-original"'
            assert raw == json.dumps(server.proxy_payload).encode()


def large_upload_replay(base, server, headers):
    block = bytes(range(256)) * 4096
    payload = block * 33 + b"end"
    mime = "application/octet-stream"
    status, _, raw = request(
        base,
        "/bff/files/upload",
        headers=headers | {"Content-Type": mime},
        body=payload,
        timeout=30,
    )
    assert status == 200 and json.loads(raw) == {"attempt": 2}, (status, raw)
    expected = (len(payload), hashlib.sha256(payload).hexdigest(), mime)
    assert len(server.uploads) == 2 and all(
        record[:3] == expected for record in server.uploads
    )
    assert server.uploads[0][3] != server.uploads[1][3]


def browser(base, server):
    preflight = {
        "Origin": "https://app.example.test",
        "Access-Control-Request-Method": "POST",
        "Access-Control-Request-Headers": "x-csrf-token",
    }
    status, h, _ = request(base, "/bff/auth/login", method="OPTIONS", headers=preflight)
    assert (
        status == 200
        and h["Access-Control-Allow-Origin"] == preflight["Origin"]
        and h["Access-Control-Allow-Credentials"] == "true"
    )
    bad = preflight | {"Origin": "https://unregistered.invalid"}
    assert request(base, "/bff/auth/login", method="OPTIONS", headers=bad)[0] == 400
    login = "/bff/auth/oidc/login?return_to=%2Fjobs&idp_hint=google"
    status, headers, _ = request(base, login)
    assert status == 307
    query = parse_qs(urlsplit(headers["Location"]).query)
    assert query["code_challenge_method"] == ["S256"] and query["kc_idp_hint"] == [
        "google"
    ]
    server.pkce = query["code_challenge"][0]
    callback = "/bff/auth/oidc/callback?" + urlencode(
        dict(state=query["state"][0], code="issued-code")
    )
    status, headers, body = request(base, callback)
    assert status == 303 and headers["Location"] == "/jobs", (status, body)
    assert "HttpOnly" in headers["Set-Cookie"] and "Secure" in headers["Set-Cookie"]
    cookie = {"Cookie": headers["Set-Cookie"].split(";", 1)[0]}
    assert request(base, callback)[0] == 400
    status, _, data = request(base, "/bff/auth/session", headers=cookie)
    assert status == 200 and json.loads(data)["user"]["username"] == "reader"
    assert b"access_token" not in data
    _, _, data = request(base, "/bff/auth/csrf", headers=cookie)
    csrf = json.loads(data)["csrf_token"]
    headers = cookie | {
        "Origin": "https://app.example.test",
        "X-CSRF-Token": csrf,
        "Authorization": "Bearer browser-supplied",
        "X-Company-AI-Client-IP": "fake",
        "X-Forwarded-For": "untrusted, 198.51.100.6",
        "X-Forwarded-Proto": "https",
    }
    forward = "/bff/ai_access/echo"
    assert request(base, forward, headers=cookie, json_body={})[0] == 403
    assert not server.records
    assert request(base, forward, headers=headers, json_body={})[0] == 200
    sent = server.records.pop()
    assert (
        sent["authorization"].startswith("Bearer ey") and sent["x-bff-request"] == "1"
    )
    assert not any(key in sent for key in ["cookie", "x-csrf-token", "x-forwarded-for"])
    assert (
        sent["x-company-ai-client-ip"] == "198.51.100.6"
        and sent["host"] == "example.test"
    )
    assert (
        sent["x-forwarded-host"] == "example.test"
        and sent["x-forwarded-proto"] == "https"
    )
    assert (
        sent["x-company-ai-network-proxy"]
        == "fixture-network-proof-at-least-32-characters"
    )
    assert (
        request(
            base, forward, headers=headers | {"X-Forwarded-For": "192.0.2.9, invalid"}
        )[0]
        == 403
    )
    assert not server.records
    proxy_capabilities(base, server, headers)
    large_upload_replay(base, server, headers)
    print(
        "BFF media and download capabilities, forwarded client and 33 MiB upload replay after upstream 401/refresh passed."
    )
    assert request(base, "/bff/ai_access/internal/echo", headers=headers)[0] == 404
    status, _, data = request(base, "/bff/auth/logout", headers=headers, json_body={})
    assert status == 200, data
    logout = json.loads(data)["global_logout_url"]
    assert request(base, logout)[0] == 303 and request(base, logout)[0] == 400
    assert request(base, "/bff/auth/session", headers=cookie)[0] == 401
    assert (
        request(
            base, "/login", json_body={"identifier": "reader", "password": "unused"}
        )[0]
        == 409
    )


def signup_and_password(base, mail, db):
    from sqlalchemy import text

    account = {
        "username": "applicant",
        "password": "initial-password",
        "profile": {
            "given_name": "Demo",
            "family_name": "Account",
            "email": "APPLICANT@example.org",
        },
        "accepted_terms": True,
        "terms_version": "1",
        "privacy_version": "1",
        "ai_terms_accepted": True,
        "ai_terms_version": "1",
        "notification_consent": True,
    }

    def signup(payload):
        return request(base, "/signup", json_body=payload)

    assert signup(account | {"terms_version": "outdated"})[0] == 400
    assert signup(account | {"accepted_terms": False})[0] == 400
    with db.begin() as tx:
        # The existing sample reader is inserted with a fixed ID.
        tx.execute(
            text(
                "SELECT setval(pg_get_serial_sequence('users','id'), (SELECT max(id) FROM users))"
            )
        )
    with ThreadPoolExecutor(2) as pool:
        replies = list(pool.map(lambda _: signup(account), range(2)))
    assert sorted(r[0] for r in replies) == [201, 400], replies
    created = json.loads(next(body for status, _, body in replies if status == 201))
    assert (
        created["profile"]["email"] == "applicant@example.org"
        and created["status"] == "email_unverified"
    )
    delivery = mail.mail[-1]
    link = delivery["params"]["verify_url"]
    assert (
        delivery["params"]["VERIFY_URL"] == link
        and "驗證信箱" in delivery["htmlContent"]
    )
    # A concurrent duplicate must never send an extra message or create another consent.
    assert len(mail.mail) == 1
    with db.begin() as tx:
        assert (
            tx.execute(
                text("SELECT count(*) FROM user_consents WHERE user_id=:id"),
                {"id": created["id"]},
            ).scalar_one()
            == 1
        )
    token = parse_qs(urlsplit(link).query)["token"][0]
    assert request(base, "/auth/verify-email", json_body={"token": token})[0] == 200
    with db.begin() as tx:
        tx.execute(
            text("UPDATE users SET status='active' WHERE id=:id"), {"id": created["id"]}
        )
    creds = {"identifier": "applicant", "password": "initial-password"}
    _, _, raw = request(base, "/login", json_body=creds)
    pair = json.loads(raw)
    headers = {"Authorization": "Bearer " + pair["access_token"]}
    payload = {
        "old_password": creds["password"],
        "new_password": "replacement-password",
    }
    assert (
        request(
            base,
            "/update_my_password",
            method="PUT",
            headers=headers,
            json_body=payload | {"old_password": "invalid"},
        )[0]
        == 401
    )
    assert (
        request(
            base,
            "/update_my_password",
            method="PUT",
            headers=headers,
            json_body=payload,
        )[0]
        == 200
    )
    assert request(base, "/me", headers=headers)[0] == 401
    assert (
        request(base, "/refresh", json_body={"refresh_token": pair["refresh_token"]})[0]
        == 401
    )
    assert (
        request(
            base, "/login", json_body=creds | {"password": payload["new_password"]}
        )[0]
        == 200
    )
    denied = account | {
        "username": "rejected-delivery",
        "profile": account["profile"] | {"email": "rejected@example.org"},
    }
    mail.mail_status = 400
    assert signup(denied)[0] == 500
    bad_token = parse_qs(urlsplit(mail.mail[-1]["params"]["verify_url"]).query)[
        "token"
    ][0]
    assert request(base, "/auth/verify-email", json_body={"token": bad_token})[0] == 400
    mail.mail_status = 503
    status, _, raw = request(
        base, "/auth/resend-verification", json_body={"email": "rejected@example.org"}
    )
    assert status == 200 and json.loads(raw)["code"] == "verification_email_pending"
    mail.mail_status = 200


def broker(base, mock, secret):
    """Use registered redirect URIs, fresh Keycloak sessions and signed internal redemption requests."""
    import hmac

    def post(path, data, headers=None):
        status, _, body = request(base, path, json_body=data, headers=headers)
        return status, json.loads(body)

    begin = "/auth/native-social/exchanges"
    redirect = "com.changdar.visionnaire:/oauthredirect"
    payload = dict(
        client_id="visionnaire-mobile",
        redirect_uri=redirect,
        code_challenge="X" * 43,
        code_challenge_method="S256",
        provider="google",
        state="state",
    )
    assert post(begin, payload | {"redirect_uri": "https://wrong.example/"})[0] == 400

    def exchange(sub, email):
        status, result = post(begin, payload)
        assert status == 200, result
        assertion = mock.signed(
            "accounts.google.com", sub, email, nonce=result["nonce"]
        )
        status, data = post(
            begin + "/complete",
            dict(transaction_id=result["transaction_id"], id_token=assertion),
        )
        return result["transaction_id"], status, data

    transaction, status, data = exchange("broker-only", "unlinked@example.org")
    assert status == 200 and parse_qs(urlsplit(data["authorization_url"]).query)[
        "native_social_exchange"
    ] == [transaction]
    body = {k: payload[k] for k in ("client_id", "redirect_uri", "code_challenge")} | {
        "transaction_id": transaction
    }

    def signed(path, data, legacy=False):
        stamp = str(int(time.time()))
        message = json.dumps(data).encode()
        prefix = b"visionnaire:legacy-password-migration:v1." if legacy else b""
        digest = hmac.digest(
            secret.encode(), prefix + stamp.encode() + b"." + message, "sha256"
        )
        name = "X-Visionnaire-Legacy-Signature" if legacy else "X-Visionnaire-Signature"
        value = (
            digest.hex()
            if legacy
            else base64.urlsafe_b64encode(digest).decode().rstrip("=")
        )
        return post(path, data, {"X-Visionnaire-Timestamp": stamp, name: value})

    redeem = "/auth/native-social/keycloak/redeem"
    assert post(redeem, body)[0] == 401
    assert signed(redeem, body) == (
        200,
        {
            "provider": "google",
            "provider_subject_b64": base64.urlsafe_b64encode(b"broker-only")
            .decode()
            .rstrip("="),
        },
    )
    assert signed(redeem, body)[0] == 401
    headers = {
        "Authorization": "Bearer "
        + mock.signed(
            mock.issuer,
            "reader",
            "test@example.org",
            aud="fixture-api",
            auth_time=int(time.time()),
            sid="live-session",
        )
    }
    confirm = "/auth/native-social/email-link-confirmations/complete"
    _, status, data = exchange("new-link", "test@example.org")
    assert status == 409 and data["detail"]["code"] == "account_link_required", data
    assert post(
        confirm, {"transaction_id": data["detail"]["link_transaction_id"]}, headers
    ) == (200, {"provider": "google", "status": "linked"})
    assert (
        post(
            confirm, {"transaction_id": data["detail"]["link_transaction_id"]}, headers
        )[0]
        == 401
    )
    links = "/auth/native-social/links"
    status, data = post(links, {"provider": "google"}, headers)
    assert status == 200, data
    assertion = mock.signed(
        "accounts.google.com", "new-link", "test@example.org", nonce=data["nonce"]
    )
    assert post(
        links + "/complete",
        {"transaction_id": data["transaction_id"], "id_token": assertion},
        headers,
    ) == (200, {"provider": "google", "status": "already_linked"})
    legacy = "/auth/legacy-password/keycloak/"
    legacy_body = {"keycloak_subject": "reader", "password": "測試密碼長度夠八個字"}
    assert post(legacy + "verify", legacy_body)[0] == 401
    status, result = signed(legacy + "verify", legacy_body, True)
    assert status == 200, result
    migration = {
        "keycloak_subject": "reader",
        "migration_token": result["migration_token"],
    }
    assert signed(legacy + "complete", migration, True) == (
        200,
        {"status": "completed"},
    )
    assert (
        signed(legacy + "complete", migration, True)[0] == 401
        and signed(legacy + "verify", legacy_body, True)[0] == 401
    )


if __name__ == "__main__":
    import os
    import sys
    from types import SimpleNamespace

    address, origin = sys.argv[1:]

    def signed(iss, sub, email, **fields):
        status, _, body = request(
            origin,
            "/mint-test-claims",
            json_body=dict(iss=iss, sub=sub, email=email) | fields,
        )
        assert status == 200
        return json.loads(body)

    broker(
        "http://" + address,
        SimpleNamespace(issuer=origin, signed=signed),
        os.environ["NATIVE_SOCIAL_EXCHANGE_SHARED_SECRET"],
    )
