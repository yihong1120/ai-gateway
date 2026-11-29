"""Stock WebUI authentication + Rust EIP server + disposable PG; private loopback Netask."""

import argparse
from contextlib import ExitStack
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import threading
import time
from urllib.parse import parse_qs, urlsplit

WS = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(WS / "tests"))


def wait_http(client, url, process):
    for _ in range(450):
        if process.poll() is not None:
            raise RuntimeError(f"fixture process ended with {process.returncode}")
        try:
            if client.get(url).status_code < 500:
                return
        except OSError:
            pass
        except Exception as exc:
            import httpx

            if not isinstance(exc, httpx.TransportError):
                raise
        time.sleep(0.2)
    raise RuntimeError("fixture HTTP did not become ready")


class Netask(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, body, cookie=False, upload_token=None):
        self.send_response(200)
        if upload_token:
            self.send_header("Authorization", "Bearer " + upload_token)
        if cookie:
            self.send_header("Set-Cookie", "PHPSESSID=fixture; Path=/")
        self.end_headers()
        self.wfile.write(body.encode())

    def do_GET(self):
        if self.path.startswith("/fo1/d-calendar-"):
            assert "Xu100" in self.headers["Cookie"]
            attachment = self.server.uploads[self.path.rsplit("-", 1)[1]]
            self.send_response(200)
            self.end_headers()
            data = attachment["body"]
            if getattr(self.server, "corrupt_attachment", False):
                data = data[:-1] + bytes([data[-1] ^ 1])
            self.wfile.write(data)
            return
        if self.path == "/fo1/d-test":
            from http.cookies import SimpleCookie
            identity = SimpleCookie(self.headers["Cookie"])["u_str"].value.split(",")[0]
            if getattr(self.server, "download_barrier", None):
                with self.server.load_lock:
                    self.server.downloading.append(identity)
                    if len(self.server.downloading) == 4:
                        self.server.download_barrier[0].set()
                assert self.server.download_barrier[1].wait(20)
                assert identity in {"Xu" + v for k, v in self.server.identities.items() if k.startswith("scan")}
            else:
                assert identity == "Xu100"
            self.send_response(200)
            self.end_headers()
            self.wfile.write(self.server.pdf)
            return
        assert self.path == "/login"
        self.reply('<input name="_token" value="testcsrf">', True)

    def do_POST(self):
        assert "PHPSESSID=fixture" in self.headers.get("Cookie", "")
        def js_day(fields):
            year, month, day = map(int, fields[1].split("-"))
            return f"new Date({year}, {month-1}, {day}, 0, 0, 0)"
        body = self.rfile.read(int(self.headers["Content-Length"]))
        if self.path.startswith("/tw/fm/att_upload.php?"):
            assert self.headers["Content-Type"] == "application/octet-stream"
            assert self.headers["Authorization"] == "Bearer synthetic-rpc-token"
            assert "Xu100" in self.headers["Cookie"]
            name = parse_qs(urlsplit(self.path).query)["filename"][0]
            key = str(len(self.server.uploads) + 1)
            report = {"id":key,"size":len(body),"url":f"/fo1/v-calendar-{key}","filename":name}
            self.server.uploads[key] = {"body":body, **report}
            return self.reply(json.dumps({"status":True,"data":report}))
        if self.headers.get("Content-Type", "").startswith("multipart/form-data"):
            assert self.path == "/rpc2.php" and b'filename="calendar.csv"' in body
            from calendar_csv_fixture import staged_rows
            rows = staged_rows(self.headers["Content-Type"], body)
            return self.reply("var data=" + json.dumps([[0], *rows]) + ";")
        values = {k: v[0] for k, v in parse_qs(body.decode(), keep_blank_values=True).items()}
        if self.path == "/tw/findex.php":
            assert values["_token"] == "testcsrf"
            assert self.headers["User-Agent"] == "ai-gateway-netask/1.0"
            return self.reply("<script>localStorage.setItem('token', JSON.stringify('synthetic-upload-token'));</script>")
        assert self.path == "/rpc2.php"
        if values["__rpcname"] == "Office3Login":
            name = values["login_name"]
            self.server.logins.append(name)
            identity = self.server.identities[name]
            data = [[int(values["login_passwd"] == "synthetic-password")], [], ["", "Xu" + identity + ",role"]]
        else:
            assert values["u_str"] in {f"Xu{identity},role" for identity in self.server.identities.values()}
            assert "u_str=" + values["u_str"] in self.headers["Cookie"]
            if values["__tag"] == "PM_List":
                assert values["__rpcname"] == "List" and values["ap_name"] == "pm"
                row = [""] * 13
                row[4], row[6], row[12] = "72", "07-River Crossing", "Ru200,Ru100"
                data = [[0], row]
            elif values["__tag"] == "edit_event" and "att_id[0]" not in values:
                assert values["__rpcname"] == "Update" and values["update_history"] == "0"
                members = set(values["pub"].split(","))
                assert values["proj_id"] == "72" and members == {"Ru100","Ru200"} and values["public"] == "0"
                assert values["event_id"] not in self.server.sharing
                self.server.sharing[values["event_id"]] = (values["proj_id"], members)
                data = [[0]]
            elif values["__tag"] == "isDepLst":
                assert values["__rpcname"] == "PerManDepList" and values["ProjName"] == "WEBOFFICE3"
                data = [[0], ["", "", "", "", "81"]]
                return self.reply("var data=" + json.dumps(data) + ";", upload_token="synthetic-rpc-token")
            elif values["__tag"] == "edit_event":
                assert values["__rpcname"] == "Update" and values["update_history"] == "1"
                event_id = values["event_id"]
                project, members = self.server.sharing.get(event_id, ("", {"Ru100"}))
                assert values["proj_id"] == project and set(values["pub"].split(",")) == members
                assert values["public"] == "0"
                assert values["att_ownerid[0]"] == "100" and values["att_siteid[0]"] == "81"
                assert values["att_oid[0]"] == "undefined" and "att_id[1]" not in values
                key = values["att_id[0]"]
                saved = self.server.uploads[key]
                assert saved["filename"] == values["att_name[0]"] and saved["url"] == values["att_url[0]"]
                assert event_id not in self.server.attached
                self.server.attached[event_id] = [["100", key, saved["filename"], saved["url"], "", "", ""]]
                data = [[0]]
            elif values["__tag"] == "import_ready":
                assert values["__rpcname"] == "Update"
                fields = values["import_data"].split(",")
                assert len(fields) == 32 and fields[-3:] == ["Ru100", "", "Ru100"] and fields[14] == "1"
                self.server.created.append(fields)
                if gate := getattr(self.server, "calendar_write_gate", None):
                    gate[0].set()
                    assert gate[1].wait(20)
                    return
                data = [[0]]
            elif values["__tag"] == "delitem":
                assert values["__rpcname"] == "Delete" and values["ap_name"] == "cm"
                event_id = values["event_id"]
                assert values["u_str"] == "Xu100,role"
                assert event_id in self.server.allowed_deletes and event_id not in self.server.delete_requests
                self.server.delete_requests.append(event_id)
                if event_id not in self.server.unconfirmed_deletes:
                    self.server.deleted.add(event_id)
                data = [[0, ""]]
            elif values["__tag"] == "event_list":
                data = [[0]]
                for number, fields in enumerate(self.server.created, 1):
                    if not values["start_date"] <= fields[1] <= values["end_date"]:
                        continue
                    event_id = self.server.event_ids.get(number, f"2026-11-28 12:00:00;{number}")
                    if event_id in self.server.deleted:
                        continue
                    row = [""] * 20
                    row[0], row[2], row[6], row[7], row[8] = (
                        self.server.event_owners.get(event_id, "100"),
                        event_id,
                        fields[0],
                        js_day(fields),
                        "1",
                    )
                    data.append(row)
            elif values["__tag"] == "viewdtl":
                event_id = values["event_id"]
                assert event_id not in self.server.deleted
                self.server.detail_reads.append(event_id)
                fields = self.server.created[int(event_id.split(";")[1]) - 1]
                row = [""] * 43
                row[0], row[2], row[8], row[9], row[10], row[13], row[14] = (
                    event_id,
                    self.server.event_owners.get(event_id, "100"),
                    fields[0],
                    js_day(fields),
                    "1",
                    fields[20],
                    fields[19],
                )
                row[11:13] = [fields[2], fields[4]]
                row[37:42] = fields[23:28]
                row[1] = f"form-{len(self.server.detail_reads)}"
                if event_id in self.server.sharing:
                    project, members = self.server.sharing[event_id]
                    row[4], row[15] = project, ",".join(sorted(members))
                    self.server.sharing_reads.append(event_id)
                row[22] = row[23] = "0"
                attachments = self.server.attached.get(event_id, [])
                if attachments:
                    self.server.attachment_reads.append(event_id)
                data = [[0], row, [len(attachments)], *attachments]
            elif values["__tag"] == "flow_list":
                row = [""] * 20
                if getattr(self.server, "load_test", False) and values["curfolder"] == "inbox":
                    with self.server.load_lock:
                        self.server.inbox_requests.append(values["u_str"])
                        if len(self.server.inbox_requests) == 4:
                            self.server.four_accounts.set()
                    assert self.server.release_accounts.wait(15)
                if gate := getattr(self.server, "scan_gate", None):
                    entered, release = gate
                    entered.set()
                    assert release.wait(15)
                row[0], row[3], row[7] = getattr(self.server, "flow_id", "99"), "合成公文", "2026-11-21 08:00:00"
                data = [[0], row]
                if getattr(self.server, "extra_flow", False):
                    data.insert(1, ["110", *row[1:]])
            else:
                assert values["__tag"] == "flow_detail" and values["flow_id"] == getattr(self.server, "flow_id", "99")
                row = [""] * 18
                attached = not getattr(self.server, "no_attachment", False)
                row[17] = "1" if attached else "0"
                data = [[0], row]
                if attached:
                    data.append(["", "", "synthetic.pdf", "/fo1/v-test", "", "", ""])
        self.reply("var data=" + json.dumps(data) + ";")


def stop(process):
    if process.poll() is None:
        process.terminate()
        process.wait(timeout=30)


def child(binary):
    import httpx
    import psycopg

    env = dict(os.environ)
    raw = "http://127.0.0.1:18095"
    base = "http://127.0.0.1:18093/api/v1/eip/"
    env.update(COMPANY_AGENT_WEBUI_URL=raw, EIP_WEBUI_ORIGIN="https://workbench.test")
    assert "RUST_EIP_HOST_SOCKET" not in env and "PYTHONPATH" not in env
    env["OFFICIAL_DOCUMENT_LITELLM_API_KEY"] = "fixture-dedicated"
    with ExitStack() as stack:
        nc = ThreadingHTTPServer(("127.0.0.1", 0), Netask)
        nc.created = []
        nc.logins = []
        nc.detail_reads = []
        nc.attachment_reads = []
        nc.uploads = {}
        nc.attached = {}
        nc.sharing = {}
        nc.sharing_reads = []
        nc.event_ids = {}
        nc.event_owners = {}
        nc.allowed_deletes = set()
        nc.unconfirmed_deletes = set()
        nc.deleted = set()
        nc.delete_requests = []
        batch_users = [f"scan{i}" for i in range(7)]
        nc.identities = {"first": "100", "second": "200", **{name: str(300+i) for i, name in enumerate(batch_users)}}
        import pymupdf

        pdf = pymupdf.open()
        page = pdf.new_page()
        for i, line in enumerate(
            [
                "2026-08-13",
                "WORK-178",
                "Delivery instructions for project Alpha",
                "This is a synthetic PDF for native processing and text extraction without OCR.",
            ]
        ):
            page.insert_text((20, 50 + 20 * i), line)
        nc.pdf = pdf.tobytes()
        stack.callback(nc.server_close)
        threading.Thread(target=nc.serve_forever, daemon=True).start()
        stack.callback(nc.shutdown)
        env["WORKBENCH_FIXTURE_NETASK_PORT"] = str(nc.server_port)
        # Exercise stock WebUI's persistent single-token sign-out path.
        from redis import Redis
        from redis.exceptions import ConnectionError as RedisConnectionError
        env["REDIS_URL"] = "redis://127.0.0.1:16379/0"
        env["JWT_EXPIRES_IN"] = "1h"
        redis_proc = subprocess.Popen(["redis-server", "--bind", "127.0.0.1", "--port", "16379",
                                       "--save", "", "--appendonly", "no", "--dir", env["HOME"]], env=env)
        stack.callback(stop, redis_proc)
        redis = stack.enter_context(Redis.from_url(env["REDIS_URL"]))
        for _ in range(100):
            try:
                if redis.ping():
                    break
            except RedisConnectionError:
                pass
            except OSError:
                pass
            time.sleep(0.05)
        assert redis.ping()
        rawproc = subprocess.Popen(
            [
                sys.executable,
                "-m",
                "uvicorn",
                "open_webui.main:app",
                "--host",
                "127.0.0.1",
                "--port",
                "18095",
                "--log-level",
                "warning",
            ],
            env=env,
        )
        stack.callback(stop, rawproc)
        c = stack.enter_context(httpx.Client(timeout=10, trust_env=False))
        wait_http(c, raw + "/health", rawproc)

        def start():
            proc = subprocess.Popen([binary, "--ignored", "--exact", "standalone_http_entry", "--nocapture"], env=env)
            stack.callback(stop, proc)
            wait_http(c, base + "status", proc)
            return proc

        for overrides, failure in [
            ({"STORAGE_PROVIDER": "s3"}, "Local WebUI uploads directory is required"),
            ({"OFFICIAL_DOCUMENT_LITELLM_API_KEY": ""}, "requires the dedicated document model credential"),
        ]:
            rejected = subprocess.run([binary, "--ignored", "--exact", "standalone_http_entry"],
                                      env={**env, "EIP_STANDALONE_DELIVERY": "true", **overrides},
                                      capture_output=True, text=True, timeout=10)
            assert rejected.returncode and failure in rejected.stdout + rejected.stderr
        workbench = start()
        # Provision accounts using stock WebUI's model API. The browser then signs
        # each one in against the real stock HTTP handler and gets a real session.
        import asyncio
        from open_webui.models.auths import Auths
        from open_webui.utils.auth import get_password_hash

        async def provision():
            password = await get_password_hash("Synthetic-only-workbench9!")
            for name, role in (("admin", "admin"), ("alice", "user"), ("bob", "user"), ("pending", "pending"), *((name, "user") for name in batch_users)):
                await Auths.insert_new_auth(
                    name + "@example.com", password, name, role=role, oauth={"oidc": {"sub": name}}
                )

        asyncio.run(provision())

        def signin(name):
            r = c.post(
                raw + "/api/v1/auths/signin",
                json={"email": name + "@example.com", "password": "Synthetic-only-workbench9!"},
            )
            assert r.status_code == 200, (r.status_code, r.text)
            c.cookies.clear()
            return r.json()["id"], r.json()["token"]

        users = {name: signin(name) for name in ("admin", "alice", "bob", "pending", *batch_users)}
        db = stack.enter_context(psycopg.connect(env["EIP_DATABASE_URL"], autocommit=True))
        client = lambda who: {"Authorization": "Bearer " + users[who][1]}

        def get(path, user="alice"):
            return c.get(base + path, headers=client(user))

        def post(path, body, user="alice", **extra):
            headers = {**client(user), "Origin": env["EIP_WEBUI_ORIGIN"], "X-EIP-Action": "1", **extra}
            return c.post(base + path, headers=headers, json=body)

        def link(acct="first", save=False, user="alice", password="synthetic-password"):
            return post("link", dict(account=acct, password=password, save_credentials=save, accept_http=True), user)

        assert c.get(base + "status").status_code == 401 and get("status", "pending").status_code == 403
        assert get("health").status_code == 403
        workers = get("health", "admin").json()["workers"]
        assert workers["cleanup"]["successes"] > 0 and workers["scheduler"]["status"] == "stopped"
        assert not get("status").json()["linked"]
        assert post("link", {}, Origin="https://wrong.invalid").status_code in (403, 422)
        assert post("session/restore", {}).status_code == 400
        assert link().status_code == 200 and get("status").json()["account"] == "first"
        active = lambda: db.execute("SELECT owner,generation,secret FROM eip_native_fixture.accounts").fetchall()
        assert active() == []
        assert link(save=True).status_code == 200
        assert (
            len(active()) == 1
            and active()[0][0] == users["alice"][0]
            and b"synthetic-password" not in bytes(active()[0][2])
        )
        assert link(save=True, user="bob").status_code == 400
        assert link("second", user="bob").status_code == 200
        docs = {"folder": "inbox", "start": "2026-11-01", "end": "2026-11-28"}
        assert post("documents", docs, Origin="https://other.invalid").status_code == 403
        d = post("documents", docs)
        assert d.status_code == 200, d.text
        document = d.json()["documents"][0]
        assert document["subject"] == "合成公文" and set(document) == {"subject", "date", "handle"}
        handle = {"handle": document["handle"]}
        assert post("attachments", handle, "bob").status_code == 400
        files = post("attachments", handle).json()["attachments"]
        assert files[0]["name"] == "synthetic.pdf" and set(files[0]) == {"name", "handle"}
        from standalone_operations import calendar, documents

        calendar(c, raw, post, client, nc, db, users)
        observed = documents(c, raw, post, get, client, nc, db, users, stack, files[0]["handle"])
        assert link(password="bad").status_code == 400
        assert post("session/restore", {}).status_code == 200
        assert post("attachments", handle).status_code == 200
        assert post("automatic/pause", {}).json() == {"paused": True}
        assert post("attachments", handle).status_code == 400
        assert get("jobs/native-nonexistent").status_code == 404
        stop(workbench)
        workbench = start()
        assert not get("status").json()["linked"] and not get("status", "bob").json()["linked"]
        assert post("documents", docs).status_code == 200 and post("documents", docs, "bob").status_code == 400
        assert post("unlink", {}).json() == {"linked": False} and active() == []
        assert post("session/restore", {}).status_code == 400
        from standalone_discovery import check as check_discovery

        workbench = check_discovery(env, db, nc, users, get, post, start, stop, workbench)
        from standalone_delivery import check as check_delivery

        check_delivery(env, db, nc, users, get, post, start, stop, workbench, c, raw, client, signin, observed, redis)
        from standalone_private_canary import check as check_canary

        check_canary(binary, db, env, users["alice"][0], nc, observed)
        for _ in range(5):
            assert link("second", password="wrong").status_code == 400
        assert "頻繁" in link().json()["detail"]
        print(
            "Raw Open WebUI and isolated Netask/PG verified owner, consent, cookies, saved/revoked generations, opaque handles, role, rate limit and restart.",
            flush=True,
        )


def main(release=False):
    from postgres_fixture import postgres

    cargo = [
        "cargo",
        "test",
        "--manifest-path",
        str(WS / "Cargo.toml"),
        "--locked",
        "--offline",
        "-p",
        "eip-workbench",
        "--no-run",
        "--message-format=json",
    ]
    if release:
        cargo.append("--release")
    artifacts = subprocess.check_output(cargo, text=True)
    binary = next(
        a["executable"]
        for a in (json.loads(x) for x in artifacts.splitlines())
        if a.get("executable") and a["target"]["name"] == "eip-workbench"
    )
    with postgres() as dsn, TemporaryDirectory(prefix="rust-standalone-webui-") as scratch:
        root = Path(scratch)
        # Every restart in this scenario must exercise the very same build.
        binary = shutil.copy2(binary, root / "eip-workbench-test")
        with open(binary, "rb") as fixture:
            checksum = hashlib.file_digest(fixture, "sha256").hexdigest()
        print(f"Standalone Rust fixture SHA-256 {checksum}", flush=True)
        for folder in ("data", "frontend/static", "static", "private", "cache"):
            (root / folder).mkdir(mode=0o700, parents=True)
        (root / "frontend/index.html").write_text("<html></html>")
        policy = root / "private/document-valves.json"
        policy.write_text("{}")
        policy.chmod(0o600)
        env = dict(
            PATH=os.environ["PATH"],
            DATABASE_URL=dsn,
            EIP_DATABASE_URL=dsn,
            COMPANY_AGENT_DATABASE_URL=dsn,
            COMPANY_AGENT_DB_SCHEMA="company_agent_standalone",
            RUST_EIP_DOCUMENT_VALVES_FILE=str(policy),
            EIP_DB_SCHEMA="eip_native_fixture",
            EIP_AUTOMATION_KEY_FILE=str(root / "private/eip.key"),
            HOME=scratch,
            DATA_DIR=str(root / "data"),
            FRONTEND_BUILD_DIR=str(root / "frontend"),
            STATIC_DIR=str(root / "static"),
            WEBUI_SECRET_KEY="standalone-fixture-secret-for-this-namespace-only",
            ENABLE_SIGNUP="true",
            RAG_EMBEDDING_ENGINE="openai",
            RAG_EMBEDDING_MODEL="",
            OPENAI_API_BASE_URLS="http://127.0.0.1:1/v1",
            OPENAI_API_KEYS="fixture",
            ANONYMIZED_TELEMETRY="False",
            FROM_INIT_PY="true",
            OFFLINE_MODE="true",
            HF_HUB_OFFLINE="1",
            PYTHON_DOTENV_DISABLED="1",
            HF_HOME=str(root / "cache"),
            TIKTOKEN_CACHE_DIR=str(root / "cache"),
            XDG_CACHE_HOME=str(root / "cache"),
        )
        if source := os.environ.get("EIP_FIXTURE_DOCUMENT_FUNCTION"):
            env["EIP_FIXTURE_DOCUMENT_FUNCTION"] = str(Path(source).resolve(strict=True))
        for action in ("upgrade", "init-keys"):
            subprocess.run([WS / "target/debug/workflow-schema", "eip", action], check=True, env=env)
        socket = Path(parse_qs(urlsplit(dsn).query)["host"][0])
        subprocess.run(
            [
                "bwrap",
                "--unshare-net",
                "--die-with-parent",
                "--ro-bind",
                "/",
                "/",
                "--tmpfs",
                "/tmp",
                "--dir",
                socket.parent,
                "--ro-bind",
                socket,
                socket,
                "--bind",
                root,
                root,
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
                "/dev/shm",
                "--chdir",
                root,
                "--",
                sys.executable,
                Path(__file__).resolve(),
                "--child",
                binary,
            ],
            env=env,
            check=True,
            timeout=180,
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--child")
    parser.add_argument("--release", action="store_true")
    args = parser.parse_args()
    child(args.child) if args.child else main(args.release)
