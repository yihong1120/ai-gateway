"""Exercise the native workbench against isolated PostgreSQL and a TLS DSM cookie fixture."""

import concurrent.futures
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
import unicodedata
import urllib.error
import urllib.parse
import urllib.request

import psycopg
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.exceptions import InvalidTag
from company_agent.runtime.migrations import migrate


class JsonHandler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, value, code=200, cookie=None):
        data = json.dumps(value).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        if cookie:
            self.send_header("Set-Cookie", cookie)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class WebUI(JsonHandler):
    def do_GET(self):
        assert self.path == "/api/v1/auths/"
        cookie = self.headers.get("Cookie", "")
        owner = cookie.removeprefix("session=")
        if owner not in {"alice", "bob", "cara"}:
            self.reply({}, 401)
            return
        self.reply({"id": owner, "role": "user"})


class DSM(JsonHandler):
    lock = threading.Lock()
    active = {}
    calls = []
    gate = None
    entered = threading.Event()
    resume = threading.Event()

    def do_POST(self):
        assert self.path == "/webapi/entry.cgi"
        assert "Authorization" not in self.headers
        fields = dict(
            urllib.parse.parse_qsl(
                self.rfile.read(int(self.headers["Content-Length"])).decode()
            )
        )
        method = fields["method"]
        cookie = self.headers.get("Cookie", "")
        assert "_sid" not in fields
        with self.lock:
            if method == "login":
                assert (
                    not cookie
                    and fields["api"] == "SYNO.API.Auth"
                    and fields["format"] == "cookie"
                )
                account = fields["account"]
                self.calls.append((method, account))
                if fields["passwd"] != "fixture-password":
                    self.reply({"success": False, "error": {"code": 400}})
                    return
                # Each physical account's entire FileStation session must be serialized.
                key = unicodedata.normalize("NFC", account).casefold()
                assert key not in self.active.values()
                sid = str(len(self.calls))
                self.active[sid] = key
            else:
                sid = cookie.removeprefix("id=")
                assert sid in self.active
                assert "passwd" not in fields and "account" not in fields
                self.calls.append((method, self.active[sid]))
        if method == self.gate:
            self.entered.set()
            assert self.resume.wait(8), "fixture timed out waiting for parallel unlink"
        if method == "login":
            self.reply(
                {"success": True, "data": {"sid": sid}},
                cookie=f"id={sid}; Path=/webapi; Secure; HttpOnly",
            )
        elif method == "logout":
            with self.lock:
                self.active.pop(sid)
            self.reply({"success": True})
        elif method == "get":
            assert fields["api"] == "SYNO.FileStation.Info"
            self.reply({"success": True})
        else:
            assert method == "list_share" and fields["api"] == "SYNO.FileStation.List"
            assert (fields["offset"], fields["limit"]) == ("0", "100")
            # Nested directories, files and arbitrary DSM metadata cannot be published as shares.
            self.reply(
                {
                    "success": True,
                    "data": {
                        "shares": [
                            {
                                "isdir": True,
                                "path": "/工程",
                                "additional": {"private": "hidden-server-field"},
                            },
                            {"isdir": True, "path": "/工程/nested"},
                            {"isdir": False, "path": "/file"},
                        ],
                        "total": 3,
                    },
                }
            )


@contextlib.contextmanager
def serve(handler, tls=None):
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        if tls:
            server.socket = tls.wrap_socket(server.socket, server_side=True)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            yield ("https" if tls else "http") + f"://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()


def make_tls(root):
    def openssl(*args):
        subprocess.run(
            ["openssl", *args],
            cwd=root,
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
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
        "/CN=Fixture CA",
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
        "/CN=DSM",
        "-keyout",
        "leaf.key",
        "-out",
        "leaf.csr",
    )
    (root / "extensions").write_text(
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
        "extensions",
        "-out",
        "leaf.pem",
    )
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(root / "leaf.pem", root / "leaf.key")
    return tls


@contextlib.contextmanager
def postgres(root):
    bin_dir = Path(
        subprocess.check_output(["pg_config", "--bindir"], text=True).strip()
    )
    (root / "sock").mkdir()
    subprocess.run(
        [
            bin_dir / "initdb",
            "-D",
            root / "db",
            "-U",
            "fixture",
            "--auth-local=trust",
            "--auth-host=reject",
            "--no-locale",
            "--encoding=UTF8",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    subprocess.run(
        [
            bin_dir / "pg_ctl",
            "-D",
            root / "db",
            "-l",
            root / "pg.log",
            "-o",
            f"-c listen_addresses='' -k {root / 'sock'} -p 15432",
            "-w",
            "start",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    try:
        dsn = f"postgresql://fixture@localhost:15432/postgres?host={root / 'sock'}"
        migrate(dsn, "company_agent")
        with psycopg.connect(dsn, autocommit=True) as db:
            db.execute("SET search_path=company_agent")
            yield dsn, db
    finally:
        subprocess.run(
            [bin_dir / "pg_ctl", "-D", root / "db", "-m", "immediate", "stop"],
            check=True,
            stdout=subprocess.DEVNULL,
        )


def run(binary):
    with tempfile.TemporaryDirectory() as tmp, contextlib.ExitStack() as stack:
        root = Path(tmp)
        dsn, db = stack.enter_context(postgres(root))
        host = stack.enter_context(serve(WebUI))
        remote = stack.enter_context(serve(DSM, make_tls(root)))
        state = root / "state" / "company_agent"
        state.mkdir(parents=True, mode=0o700)
        key = state / "nas.key"
        key.write_bytes(os.urandom(32))
        key.chmod(0o600)
        with socket.socket() as alloc:
            alloc.bind(("127.0.0.1", 0))
            port = alloc.getsockname()[1]
        origin = "https://webui.example"
        identity = "https://nas.example"
        env = {
            "PATH": os.environ["PATH"],
            "HOME": tmp,
            "DATA_DIR": str(state.parent),
            "COMPANY_AGENT_DATABASE_URL": dsn,
            "COMPANY_AGENT_HTTP_LISTEN": f"127.0.0.1:{port}",
            "COMPANY_AGENT_WEBUI_URL": host,
            "EIP_WEBUI_ORIGIN": origin,
            "COMPANY_AGENT_NAS_URL": identity + "/",
            "COMPANY_AGENT_NAS_CONNECT_URL": remote,
            "SSL_CERT_FILE": str(root / "ca.pem"),
        }
        proc = subprocess.Popen([binary], env=env, stdout=subprocess.DEVNULL)
        stack.callback(lambda: (proc.terminate(), proc.wait(timeout=8)))
        for _ in range(120):
            if proc.poll() is not None:
                raise RuntimeError("company-agent-http failed to start")
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                    break
            except OSError:
                time.sleep(0.05)

        def call(path, owner="alice", body=None, status=200, **headers):
            req_headers = {
                "Cookie": "session=" + owner,
                "Origin": origin,
                "X-Company-Action": "1",
                "Content-Type": "application/json",
                **headers,
            }
            request = urllib.request.Request(
                f"http://127.0.0.1:{port}/agents/nas" + path,
                headers=req_headers,
                data=json.dumps(body).encode() if body is not None else None,
            )
            try:
                response = urllib.request.urlopen(request, timeout=15)
            except urllib.error.HTTPError as err:
                response = err
            with response:
                raw = response.read()
                assert response.status == status, (path, response.status, status, raw)
                assert (
                    b"fixture-password" not in raw and b"hidden-server-field" not in raw
                )
                assert response.headers["cache-control"] == "no-store"
                return json.loads(raw)

        def reset(owner):
            # Manual fixture clock advancement while retaining the request token.
            db.execute("UPDATE nas_login_limits SET next_at=0 WHERE owner=%s", (owner,))

        def pause(method):
            DSM.entered.clear()
            DSM.resume.clear()
            DSM.gate = method

        def release():
            DSM.gate = None
            DSM.resume.set()

        form = {
            "account": "Straße",
            "password": "fixture-password",
            "consent": True,
            "label": "我的工程",
        }
        call("", owner="revoked", status=401)
        assert call("")["bindings"] == [] and call("")["configured"]
        call("/bind", body=form, status=403, Origin="https://other.example")
        call("/bind", body=form, status=403, **{"X-Company-Action": "0"})
        for bad in (
            {"consent": False},
            {"url": remote},
            {"owner": "bob"},
            {"otp": "111111"},
            {"account": " a "},
            {"binding_id": "../bad"},
        ):
            call("/bind", body={**form, **bad}, status=400)
        assert not DSM.calls
        saved = call("/bind", body=form)
        revision, binding_id = saved["revision"], saved["binding_id"]
        public = [{"name": "工程", "path": "/工程"}]
        assert saved["shares"] == public and saved["bindings"][0]["account"] == "Straße"
        assert saved["bindings"][0]["label"] == "我的工程" and saved["read_only"]
        blob, account_hash = db.execute(
            "SELECT ciphertext, account_hash FROM nas_bindings WHERE owner=%s AND revision=%s",
            ("alice", revision),
        ).fetchone()
        crypt = AESGCM(key.read_bytes())
        assert json.loads(
            crypt.decrypt(blob[:12], blob[12:], ("alice:" + revision).encode())
        ) == dict(
            url=identity,
            account=form["account"],
            password=form["password"],
            label=form["label"],
        )
        assert (
            account_hash
            == hashlib.sha256((identity + "\0strasse").encode()).hexdigest()
        )
        try:
            crypt.decrypt(blob[:12], blob[12:], ("bob:" + revision).encode())
        except InvalidTag:
            pass
        else:
            raise AssertionError("encrypted credential was transferable")
        before = len(DSM.calls)
        call("/bind", body=form, status=400)
        call(
            "/test",
            owner="bob",
            body={"binding_id": binding_id},
            status=400,
            **{"X-User-Id": "alice"},
        )
        call("/unlink", owner="bob", body={"binding_id": binding_id}, status=400)
        call("/bind", owner="bob", body={**form, "binding_id": binding_id}, status=400)
        assert len(DSM.calls) == before and not call("", owner="bob")["bound"]
        call("/bind", owner="bob", body={**form, "account": "STRASSE"}, status=400)
        assert not call("", owner="bob")["bound"]
        with concurrent.futures.ThreadPoolExecutor(max_workers=3) as workers:
            tests = list(
                workers.map(
                    lambda _: call("/test", body={"binding_id": binding_id}), range(3)
                )
            )
            assert all(x["shares"] == public for x in tests)
            assert not DSM.active
            reset("alice")
            second = call("/bind", body={**form, "account": "second"})
            assert len(second["bindings"]) == 2
            call("/test", body={}, status=400)
            call("/unlink", body={}, status=400)
            reset("alice")
            updated = call("/bind", body={**form, "binding_id": binding_id})
            assert (
                updated["binding_id"] == binding_id and updated["revision"] != revision
            )
            assert not db.execute(
                "SELECT 1 FROM nas_bindings WHERE owner=%s AND revision=%s",
                ("alice", revision),
            ).fetchone()
            # Python-written legacy seal can be verified using the native test endpoint.
            rev = updated["revision"]
            nonce = os.urandom(12)
            legacy = json.dumps(
                {
                    "url": identity,
                    "account": form["account"],
                    "password": form["password"],
                }
            ).encode()
            encrypted = nonce + crypt.encrypt(nonce, legacy, ("alice:" + rev).encode())
            db.execute(
                "UPDATE nas_bindings SET ciphertext=%s WHERE owner=%s AND revision=%s",
                (encrypted, "alice", rev),
            )
            assert call("/test", body={"binding_id": binding_id})["shares"] == public
            pause("list_share")
            pending = workers.submit(
                call, "/test", "alice", {"binding_id": binding_id}, 400
            )
            assert DSM.entered.wait(5)
            after = call("/unlink", body={"binding_id": binding_id})
            assert (
                len(after["bindings"]) == 1
                and after["binding_id"] == second["binding_id"]
            )
            release()
            pending.result()
            assert not DSM.active
            pause("login")
            pending = workers.submit(call, "/bind", "cara", form, 400)
            assert DSM.entered.wait(5)
            assert not call("/unlink", owner="cara", body={})["bound"]
            release()
            assert "取消" in pending.result()["detail"]
            assert not call("", owner="cara")["bound"] and not DSM.active
        reset("bob")
        before = len(DSM.calls)
        call("/bind", owner="bob", body={**form, "password": "wrong"}, status=403)
        call("/bind", owner="bob", body=form, status=400)
        assert len(DSM.calls) == before + 1
        # An unavailable key cannot be regenerated while ciphertext exists.
        key.rename(root / "saved-key")
        call("", status=503)
        assert not key.exists()
        (root / "saved-key").rename(key)
        assert call("/unlink", body={})["bindings"] == []
        assert db.execute(
            "SELECT count(*) FROM audit WHERE owner='alice' AND action='nas_bind'"
        ).fetchone() == (3,)
        assert not DSM.active
        print(
            "NAS HTTP contracts passed: owner/actions, consent, AES-GCM cross-language and Unicode identity, read-only shares, rate limiting, revision invalidation and concurrent unlink/login"
        )


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve(strict=True))
