"""Exercise management contracts against an isolated PostgreSQL/Redis service pair."""

import contextlib
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from uuid import uuid4

from account_admin_contract import external_accounts, local_accounts


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@contextlib.contextmanager
def process(command, env, log):
    with log.open("ab") as out:
        proc = subprocess.Popen(command, env=env, stdout=out, stderr=out)
        try:
            yield proc
        finally:
            proc.terminate()
            proc.wait(timeout=10)


def wait_for(port_num, proc):
    for _ in range(150):
        if proc.poll() is not None:
            raise RuntimeError(f"fixture exited {proc.returncode}")
        try:
            socket.create_connection(("127.0.0.1", port_num), timeout=0.2).close()
            return
        except OSError:
            time.sleep(0.025)
    raise RuntimeError("fixture port unavailable")


class Streaming(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        def item(options):
            return {
                **options,
                "session_id": "stream-" + options["key"],
                "media_hls_url": "/fixture/index.m3u8?media_token=stale",
                "playback_url": "/fixture/playlist.m3u8?variant=1&mt=stale",
            }

        auth = self.headers.get("Authorization")
        options = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if auth != self.server.allowed_bearer:
            status, data = 403, {"detail": "camera_access_denied"}
        elif self.path == "/stream-playback/batch":
            status, data = (
                200,
                {"items": [item(v) for v in options["streams"]], "max_streams": 16},
            )
        elif self.path == "/stream-playback":
            status, data = 201, item(options)
        else:
            status, data = 404, {}
        body = json.dumps(data).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def run(binary):
    bindir = Path(subprocess.check_output(["pg_config", "--bindir"], text=True).strip())
    tenant, deployment = str(uuid4()), str(uuid4())
    with tempfile.TemporaryDirectory() as scratch, contextlib.ExitStack() as stack:
        root = Path(scratch)
        sock = root / "socket"
        sock.mkdir()
        psql = [
            bindir / "psql",
            "-X",
            "-qAt",
            "-v",
            "ON_ERROR_STOP=1",
            "-h",
            sock,
            "-p",
            "15432",
            "-U",
            "fixture",
            "postgres",
        ]
        subprocess.run(
            [
                bindir / "initdb",
                "-D",
                root / "data",
                "-U",
                "fixture",
                "--auth-local=trust",
                "--auth-host=reject",
                "--encoding=UTF8",
                "--no-locale",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        subprocess.run(
            [
                bindir / "pg_ctl",
                "-D",
                root / "data",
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
            [bindir / "pg_ctl", "-D", root / "data", "-m", "immediate", "stop"],
            stdout=subprocess.DEVNULL,
        )
        redis_port, http_port = port(), port()
        streaming = stack.enter_context(
            ThreadingHTTPServer(("127.0.0.1", 0), Streaming)
        )
        threading.Thread(target=streaming.serve_forever, daemon=True).start()
        stack.callback(streaming.shutdown)
        env = {
            "PATH": os.environ["PATH"],
            "HOME": scratch,
            "REDIS_HOST": "127.0.0.1",
            "REDIS_PORT": str(redis_port),
            "SQLALCHEMY_DATABASE_URI": f"postgresql://fixture@localhost:15432/postgres?host={sock}",
            "RUST_MANAGEMENT_LISTEN": f"127.0.0.1:{http_port}",
            "LOCAL_DEVELOPMENT_AUTH_ENABLED": "true",
            "LOCAL_DEVELOPMENT_DEPLOYMENT_ID": deployment,
            "AUTHJWT_SECRET_KEY": "integration-test-credential-only" * 2,
            "HCAPTCHA_ENABLED": "false",
            "DEPLOYMENT_ENROLLMENT_CODE_PEPPER": "test-pepper" * 5,
            "PLAYBACK_STREAMING_API_URL": f"http://127.0.0.1:{streaming.server_port}",
        }
        log = root / "test.log"
        wait_for(
            redis_port,
            stack.enter_context(
                process(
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
                        root,
                    ],
                    env,
                    log,
                )
            ),
        )
        fixture = (
            Path(__file__)
            .with_name("management_schema.sql")
            .read_text()
            .replace("TENANT_UUID", tenant)
            .replace("DEPLOYMENT_UUID", deployment)
        )
        subprocess.run(psql, input=fixture, text=True, check=True)
        app = stack.enter_context(process([binary], env, log))
        wait_for(http_port, app)

        def request(method, path, status, token=None, payload=None):
            data = json.dumps(payload).encode() if payload is not None else None
            headers = {"Content-Type": "application/json"}
            if token:
                headers["authorization"] = "Bearer " + token
            req = urllib.request.Request(
                f"http://127.0.0.1:{http_port}" + path, data, headers, method=method
            )
            try:
                res = urllib.request.urlopen(req, timeout=5)
            except urllib.error.HTTPError as failure:
                res = failure
            with res:
                body = res.read()
                assert res.status == status, (
                    method,
                    path,
                    res.status,
                    body,
                    log.read_text()[-500:],
                )
                if path.startswith("/api/playback"):
                    assert res.headers["cache-control"] == "no-store"
                return json.loads(body) if body else None

        def login(name):
            return request(
                "POST",
                "/login",
                200,
                payload={"identifier": name, "password": "fixture-password"},
            )["access_token"]

        root_key, admin, member = map(login, ["ChangDar", "admin", "member"])
        request("GET", "/admin/tenants", 401)
        request("GET", "/admin/tenants", 403, admin)
        request("GET", "/deployment-enrollment-codes", 403, member)
        made = request("POST", "/admin/tenants", 201, root_key, {"name": "another"})
        dep = request(
            "POST",
            "/admin/deployments",
            201,
            root_key,
            {
                "tenant_id": made["id"],
                "api_base_url": "https://other.example/hazard/api",
            },
        )
        request(
            "PATCH",
            "/admin/tenants/" + made["id"],
            200,
            root_key,
            {"status": "disabled"},
        )
        dep2 = request(
            "PATCH",
            "/admin/deployments/" + dep["id"],
            200,
            root_key,
            {"status": "revoked"},
        )
        assert dep2["config_revision"] == 3
        assert (
            request(
                "PATCH",
                "/admin/deployments/" + dep["id"],
                200,
                root_key,
                {"status": "revoked"},
            )["config_revision"]
            == 3
        )
        minted = request(
            "POST",
            "/deployment-enrollment-codes",
            200,
            admin,
            {"expires_in_minutes": 1},
        )
        items = request("GET", "/deployment-enrollment-codes", 200, admin)["items"]
        assert items[0]["id"] == minted["id"] and set(items[0]) == {
            "id",
            "status",
            "expires_at",
        }
        for _ in range(2):
            request(
                "DELETE", "/deployment-enrollment-codes/" + minted["id"], 204, admin
            )
        assert (
            request("GET", "/deployment-enrollment-codes", 200, admin)["items"][0][
                "status"
            ]
            == "revoked"
        )
        stream = {"site_id": 1, "stream_name": "cam", "video_url": "rtsp://camera/1"}
        made = request("POST", "/create_stream_config", 200, admin, stream)
        request(
            "POST",
            "/create_stream_config",
            403,
            admin,
            {**stream, "stream_name": "over-quota"},
        )
        assert (
            request("GET", "/list_stream_configs?site_id=1", 200, admin)[0][
                "stream_name"
            ]
            == "cam"
        )
        request("GET", "/list_stream_configs?site_id=2", 403, admin)
        request("GET", "/sites/1/stream-config", 403, member)
        request("GET", "/group_stream_limit?group_id=2", 403, admin)
        request(
            "PUT",
            "/sites/1/stream-config",
            404,
            admin,
            {"streams": [{**stream, "id": 999}]},
        )
        request(
            "PUT",
            f"/stream_config/update/{made['id']}",
            200,
            admin,
            {"recognition_enabled": False},
        )
        assert (
            request("GET", "/sites/1/stream-config", 200, admin)[0][
                "recognition_enabled"
            ]
            is False
        )
        request("DELETE", f"/delete_stream_config/{made['id']}", 200, admin)
        assert request("GET", "/sites/1/stream-config", 200, admin) == []
        request("GET", "/list_sites", 500, admin)
        host_schema = Path(__file__).with_name("host_schema.sql").read_text()
        subprocess.run(psql, input=host_schema, text=True, check=True)
        new_site = request("POST", "/create_site", 200, admin, {"name": "construction"})
        assert new_site["group_ids"] == [1]
        site_id = new_site["id"]
        assert len(request("GET", "/list_sites", 200, admin)) == 2
        request(
            "POST",
            "/add_group_to_site",
            403,
            admin,
            {"site_id": site_id, "group_id": 2},
        )
        request(
            "POST", "/add_user_to_site", 200, admin, {"site_id": site_id, "user_id": 3}
        )
        members = request("GET", "/list_sites", 200, admin)
        assert 3 in next(s for s in members if s["id"] == site_id)["user_ids"]
        request(
            "POST",
            "/remove_user_from_site",
            200,
            admin,
            {"site_id": site_id, "user_id": 3},
        )
        request(
            "PUT",
            "/update_site",
            200,
            admin,
            {"site_id": site_id, "new_name": "renamed"},
        )
        evidence = root / "test-evidence.jpg"
        evidence.write_bytes(b"local fixture")
        subprocess.run(
            [*psql, "-v", f"path={evidence}"],
            input="INSERT INTO violations(site,image_path) VALUES('renamed', :'path');",
            text=True,
            check=True,
        )
        request("DELETE", "/delete_site", 200, root_key, {"site_id": site_id})
        assert len(request("GET", "/list_sites", 200, admin)) == 1
        job = subprocess.check_output(
            [*psql, "-c", "SELECT path FROM site_media_cleanup_jobs"], text=True
        ).strip()
        assert job == str(evidence)
        # Restart the isolated API so its first cleanup pass replays the committed job.
        app.terminate()
        app.wait(timeout=10)
        app = stack.enter_context(process([binary], env, log))
        wait_for(http_port, app)
        for _ in range(100):
            if not evidence.exists():
                break
            time.sleep(0.02)
        assert not evidence.exists()

        def rget(key):
            return subprocess.check_output(
                ["redis-cli", "-p", str(redis_port), "--raw", "GET", key], text=True
            ).strip()

        streaming.allowed_bearer = "Bearer " + member
        prefix = "/api/playback"
        single = {"site": "site-a", "camera": "cam-one", "language": "zh-TW"}
        request("POST", prefix + "/sessions", 401, payload=single)
        request("POST", prefix + "/sessions", 403, admin, single)
        one = request("POST", prefix + "/sessions", 201, member, single)
        signed = urllib.parse.parse_qs(urllib.parse.urlsplit(one["hls_url"]).query)
        assert (
            set(signed) == {"mt", "variant"}
            and len(signed["mt"]) == 1
            and signed["mt"] != ["stale"]
        )
        assert (
            one["site"] == "site-a"
            and one["mode"] == "single"
            and one["token_transport"] == "query"
        )
        assert one["hls_url"] == one["playback_url"] and one["wall_endpoint"].endswith(
            "/api/playback/walls"
        )
        token_key = (
            "media:session:" + hashlib.sha256(signed["mt"][0].encode()).hexdigest()
        )
        assert rget("media:public:" + one["id"]) == token_key
        lease = json.loads(rget(token_key))
        assert (
            lease["parent"] == "native:user:3"
            and lease["scope"] == "camera"
            and lease["camera"] == "cam-one"
        )
        assert lease["playback_sessions"]["stream-cam-one"]["stream_name"] == "cam-one"
        assert rget(lease["demand_keys"][0]) == "1"
        target = {"id": one["id"]}
        request("POST", prefix + "/sessions/renew", 401, admin, target)
        request("DELETE", prefix + "/sessions/" + one["id"], 404, admin)
        renewed = request("POST", prefix + "/sessions/renew", 200, member, target)
        assert (
            renewed["renewed"]
            and not renewed["hls_urls_changed"]
            and rget("media:public:" + one["id"]) == token_key
        )
        request("DELETE", prefix + "/sessions/" + one["id"], 204, member)
        assert not rget(token_key)
        request("POST", prefix + "/sessions/renew", 401, member, target)
        wall = request(
            "POST",
            prefix + "/walls",
            200,
            member,
            {"site": "site-a", "cameras": ["cam-one", "cam-two"], "profile": "clean"},
        )
        assert (
            wall["mode"] == "multi_stream"
            and wall["count"] == 2
            and wall["items"][1]["camera"] == "cam-two"
        )
        record = json.loads(rget(rget("media:public:" + wall["id"])))
        assert (
            record["scope"] == "batch"
            and record["cameras"] == ["cam-one", "cam-two"]
            and len(record["demand_keys"]) == 2
        )
        request(
            "POST",
            prefix + "/walls",
            422,
            member,
            {"site": "site-a", "cameras": ["repeated", "repeated"]},
        )
        local_accounts(request, root_key, admin, member, psql, tenant)
        app.terminate()
        app.wait(timeout=10)
        external_accounts(
            stack, root, env, binary, log, http_port, request, psql, process, wait_for
        )
        print(
            "tenant, deployment, invitation, stream, site, cleanup, playback, local and external account administration HTTP contracts passed"
        )


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve(strict=True))
