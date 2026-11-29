"""Bound WebUI Agent using encrypted NAS credentials and an isolated Netask inbox."""

import json
import re
import socket
import ssl
import subprocess
import time
from contextlib import contextmanager
from hashlib import file_digest, sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
from pathlib import Path
from threading import Thread
from urllib.parse import parse_qs, urlsplit

import native_agent_documents
import native_calendar_jobs
import native_research_jobs
import native_vision_jobs
from native_document_jobs import chat_turn, continue_turn, upload

DOCKET = "Bridge inspection docket 812"
NAS = "https://127.0.0.1:19511"
NAS_TEXT = "Bridge QA record approved by S7"
PRESENTATION = "工程簡報_260717/A+B+C+D完整版_工程簡報_260717.pptx"
SLIDE_TEXT = "The eastern inspection deck has four survey markers."
SECOND_SLIDE = "The inspection team meets on Tuesday."
WORD_TEXT = "Rail survey approved on day 17"
CAD_TEXT = "Bridge pier A17 inspection"


def drawing_bytes():
    # Two actual TEXT entities keep a query returning all drawing text from passing.
    header = [
        (0, "SECTION"),
        (2, "HEADER"),
        (9, "$ACADVER"),
        (1, "AC1015"),
        (0, "ENDSEC"),
    ]
    entities = [(0, "SECTION"), (2, "ENTITIES")]
    for handle, x, label in [("21", 25, CAD_TEXT), ("22", 35, "Drain outlet")]:
        entities += [
            (0, "TEXT"),
            (5, handle),
            (100, "AcDbEntity"),
            (8, "drawing"),
            (100, "AcDbText"),
            (10, x),
            (20, 10),
            (30, 0),
            (40, 1.5),
            (1, label),
            (100, "AcDbText"),
        ]
    return "".join(
        f"{code}\n{value}\n"
        for code, value in [*header, *entities, (0, "ENDSEC"), (0, "EOF")]
    ).encode()


def make_nas_certificates(root):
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
        "/CN=Fixture DSM",
        "-keyout",
        "leaf.key",
        "-out",
        "leaf.csr",
    )
    (root / "extensions").write_text(
        "basicConstraints=CA:FALSE\nsubjectAltName=IP:127.0.0.1,DNS:api.tavily.com\nextendedKeyUsage=serverAuth\n"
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
    return root / "ca.pem"


class Synology(BaseHTTPRequestHandler):
    def check_session(self):
        sessions = getattr(self.server, "sessions", None)
        cookie = self.headers.get("Cookie")
        if sessions:
            sessions.check(cookie)
        else:
            assert cookie == "id=fixture-nas-session"

    def do_GET(self):
        url = urlsplit(self.path)
        form = parse_qs(url.query)
        assert url.path == "/webapi/entry.cgi" and form["api"] == [
            "SYNO.FileStation.Download"
        ]
        assert form["method"] == ["download"]
        assert self.headers["Range"] == "bytes=0-3"
        self.check_session()
        (path,) = json.loads(form["path"][0])
        data = self.server.files[path]
        self.server.range_reads.append(path)
        self.send_response(206)
        self.send_header("Content-Range", f"bytes 0-3/{data.stat().st_size}")
        self.send_header("Content-Length", "4")
        self.end_headers()
        with data.open("rb") as src:
            self.wfile.write(src.read(4))

    def do_POST(self):
        assert self.path == "/webapi/entry.cgi"
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        form = {k: v[0] for k, v in parse_qs(raw.decode()).items()}
        method = form["method"]
        sessions = getattr(self.server, "sessions", None)
        directory = {
            "name": "home",
            "isdir": True,
            "path": "/home",
            "additional": {"real_path": "/volume1/home"},
        }
        if method == "login":
            assert not self.headers.get("Cookie") and form["format"] == "cookie"
            assert (form["account"], form["passwd"]) == (
                "fixture-nas",
                "fixture-password",
            )
            sid = sessions.login() if sessions else "fixture-nas-session"
            data = {"sid": sid}
        else:
            self.check_session()
            if method in ("get", "logout"):
                if method == "logout" and sessions:
                    sessions.logout(self.headers["Cookie"])
                data = {}
            elif method == "list_share":
                data = {"shares": [directory], "total": 1}
            elif method == "getinfo":
                (path,) = json.loads(form["path"])
                record = directory
                if path != directory["path"]:
                    record = {
                        "name": path.rsplit("/", 1)[-1],
                        "isdir": False,
                        "path": path,
                        "additional": {
                            "real_path": "/volume1" + path,
                            "size": self.server.files[path].stat().st_size,
                            "time": {"mtime": 42, "ctime": 40},
                        },
                    }
                data = {"files": [record]}
            elif method == "download":
                (path,) = json.loads(form["path"])
                self.server.downloads.append(path)
                self.send_download(self.server.files[path])
                return
            else:
                raise AssertionError(method)
        body = json.dumps({"success": True, "data": data}).encode()
        self.send_response(200)
        if method == "login":
            self.send_header(
                "Set-Cookie", f"id={sid}; Path=/webapi; HttpOnly"
            )
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def send_download(self, path):
        size = path.stat().st_size
        if size <= 20 * 1024 * 1024:
            self.send_response(200)
            self.send_header("Content-Length", str(size))
            self.end_headers()
            with path.open("rb") as src:
                while chunk := src.read(65536):
                    self.wfile.write(chunk)
            return
        self.protocol_version = "HTTP/1.1"
        self.send_response(200)
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        halfway = (size + 1) // 2 if getattr(self.server, "at_halfway", None) else None
        with path.open("rb") as src:
            while chunk := src.read(
                65536 if halfway is None else min(65536, halfway - src.tell())
            ):
                self.wfile.write(f"{len(chunk):x}\r\n".encode())
                self.wfile.write(chunk)
                self.wfile.write(b"\r\n")
                if halfway is not None and src.tell() == halfway:
                    self.wfile.flush()
                    self.server.at_halfway()
                    self.check_session()
                    halfway = None
        self.wfile.write(b"0\r\n\r\n")


class Netask(BaseHTTPRequestHandler):
    def reply(self, body, cookie=False):
        data = body.encode() if isinstance(body, str) else body
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        if cookie:
            self.send_header("Set-Cookie", "PHPSESSID=fixture; Path=/")
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/fo/owned.pdf":
            assert "u_str=Xu100,role" in self.headers["Cookie"]
            self.server.file_reads += 1
            return self.reply(self.server.fixture_pdf)
        assert self.path == "/login"
        self.reply('<input name="_token" value="testcsrf">', cookie=True)

    def do_POST(self):
        assert "PHPSESSID=fixture" in self.headers.get("Cookie", "")
        body = self.rfile.read(int(self.headers["Content-Length"]))
        if self.headers.get("Content-Type", "").startswith("multipart/form-data"):
            from calendar_csv_fixture import staged_rows

            assert (
                self.path == "/rpc2.php"
                and "u_str=Xu100,role" in self.headers["Cookie"]
            )
            rows = staged_rows(self.headers["Content-Type"], body)
            self.server.previews.append(rows)
            return self.reply("var data=" + json.dumps([[0], *rows]) + ";")
        fields = {
            k: v[0] for k, v in parse_qs(body.decode(), keep_blank_values=True).items()
        }
        if self.path == "/tw/findex.php":
            assert fields["_token"] == "testcsrf"
            return self.reply("<html></html>")
        assert self.path == "/rpc2.php"
        if fields["__rpcname"] == "Office3Login":
            assert (fields["login_name"], fields["login_passwd"]) == (
                "first",
                "synthetic-password",
            )
            data = [[1], [], ["", "Xu100,role"]]
        elif fields.get("__tag") == "flow_detail":
            assert "u_str=Xu100,role" in self.headers["Cookie"]
            row = [""] * 18
            row[17] = 1
            data = [[0], row, ["", "", "official.pdf", "/fo/owned.pdf", "", "", ""]]
        else:
            assert fields["__rpcname"] == "List" and fields["__tag"] == "flow_list"
            assert fields["curfolder"] == "inbox" and fields["page"] == "0"
            assert "u_str=Xu100,role" in self.headers["Cookie"]
            assert fields["u_str"] == "Xu100,role"
            self.server.reads.append(fields)
            if self.server.on_read:
                self.server.on_read()
            row = [""] * 20
            row[0], row[3], row[7] = "99", DOCKET, "2026-11-21 08:00:00"
            data = [[0], row]
        self.reply("var data=" + json.dumps(data) + ";")


class BoundAgent:
    def __init__(self):
        self.steps = []
        self.reads = []
        self.attempts = 0
        self.source = "eip"
        self.downloads = []

    def start(self, stack, config):
        assert socket.gethostbyname("eip.jiedar.com.tw") == "127.0.0.1"
        server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 80), Netask))
        server.reads = self.reads
        server.previews = []
        server.on_read = None
        self.server = server
        Thread(target=server.serve_forever, daemon=True).start()
        stack.callback(server.shutdown)
        dsm = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 19511), Synology))
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        folder = Path(config["EIP_AUTOMATION_KEY_FILE"]).parent
        tls.load_cert_chain(folder / "leaf.pem", folder / "leaf.key")
        self.tavily = native_research_jobs.start(stack, tls)
        dsm.socket = tls.wrap_socket(dsm.socket, server_side=True)
        dsm.downloads = self.downloads
        record = folder / "record.txt"
        record.write_text(NAS_TEXT)
        dsm.files = {"/home/record.txt": record}
        Thread(target=dsm.serve_forever, daemon=True).start()
        stack.callback(dsm.shutdown)
        config.update(COMPANY_AGENT_NAS_URL=NAS, EIP_WEBUI_ORIGIN=config["WEBUI_URL"])

    def model_step(self, payload):
        step = len(self.steps)
        self.attempts += 1
        assert payload["user"] == "native-subject"
        if self.source == "paid_document":
            name, args = native_agent_documents.model_step(self, payload, step)
        elif self.source == "calendar":
            name, args = native_calendar_jobs.model_step(self, payload, step)
        elif self.source == "cad":
            name, args = self.cad_step(payload, step)
        elif self.source == "vision":
            name, args = native_vision_jobs.model_step(self, payload, step)
        elif self.source in ("search", "search_denied"):
            name, args = native_research_jobs.model_step(self, payload, step)
        elif self.source != "eip" and step == 0:
            name, args = "delegate_knowledge", {"task": "讀取本人工作資料並回報內容。"}
        elif self.source != "eip" and step == 1:
            if self.source == "nas":
                (root,) = set(
                    re.findall(
                        r"nas_[0-9a-f]{8}_[0-9a-f]{16}",
                        payload["messages"][0]["content"],
                    )
                )
                path = "record.txt"
            else:
                root, path = self.source, "input_1.docx"
                assert root in json.dumps(payload["messages"]) and path in json.dumps(
                    payload["messages"]
                )
            name, args = (
                "read_file",
                {"root": root, "path": path, "start": 0, "limit": 5},
            )
        elif step == 0:
            name, args = "delegate_eip", {"task": "列出本人 EIP 收件匣的公文。"}
        elif step == 1:
            name, args = (
                "eip_query",
                {
                    "folder": "inbox",
                    "start": "2026-11-20",
                    "end": "2026-11-24",
                    "page": 0,
                },
            )
        else:
            assert step in (2, 3)
            marker = {"eip": DOCKET, "nas": NAS_TEXT}.get(self.source, WORD_TEXT)
            assert marker in json.dumps(payload["messages"], ensure_ascii=False), (
                self.source,
                step,
                payload["messages"][-1]["content"][:700],
            )
            name = "complete_assignment" if step == 2 else "complete_job"
            args = {"outcome": "completed", "summary": marker, "artifact_ids": []}
        assert name in [t["function"]["name"] for t in payload["tools"]]
        self.steps.append(name)
        return name, args

    def cad_step(self, payload, step):
        if step == 0:
            return "delegate_engineering", {"task": "核對圖檔內 A17 的文字。"}
        if step in (1, 2):
            args = {"root": "uploads", "path": "input_1.dxf", "view": "summary"}
            if step == 2:
                summary = json.loads(payload["messages"][-1]["content"])
                assert (
                    summary["entity_types"]["TEXT"] == 2
                    and not summary["full_drawing_verified"]
                ), summary
                args.update(view="texts", query="A17")
            return "read_cad", args
        if step == 3:
            result = json.loads(payload["messages"][-1]["content"])
            assert [row["text"] for row in result["rows"]] == [CAD_TEXT] and result[
                "total_matches"
            ] == 1
            assert (
                result["sha256"] == sha256(drawing_bytes()).hexdigest()
                and result["full_drawing_verified"] is False
            )
        assert step in (3, 4) and CAD_TEXT in json.dumps(payload["messages"])
        name = "complete_assignment" if step == 3 else "complete_job"
        return name, {"outcome": "completed", "summary": CAD_TEXT, "artifact_ids": []}

    def exercise(self, db, owner, who, other, config):
        import httpx

        with httpx.Client(
            base_url=config["WEBUI_URL"], trust_env=False, timeout=60
        ) as client:
            grant = client.post(
                "/agents/nas/bind",
                headers={
                    **who,
                    "Origin": config["EIP_WEBUI_ORIGIN"],
                    "X-Company-Action": "1",
                },
                json={
                    "account": "fixture-nas",
                    "password": "fixture-password",
                    "consent": True,
                    "label": "我的 NAS",
                },
            )
            assert grant.is_success and grant.json()["usable"], grant.text[:400]
            revision = grant.json()["revision"]
            link = client.post(
                "/api/v1/eip/link",
                headers={
                    **who,
                    "Origin": config["EIP_WEBUI_ORIGIN"],
                    "X-EIP-Action": "1",
                },
                json={
                    "account": "first",
                    "password": "synthetic-password",
                    "save_credentials": True,
                    "accept_http": True,
                },
            )
            assert link.is_success, link.text[:400]
            (generation,) = db.execute(
                "SELECT generation FROM eip.accounts WHERE owner=%s AND secret IS NOT NULL",
                (owner,),
            ).fetchone()
            body = chat_turn(
                client,
                who,
                "company_work_assistant",
                "請列出我 2026-11-20 至 2026-11-24 EIP 收件匣的公文標題。",
            )
            reply = client.post("/api/chat/completions", headers=who, json=body)
            assert reply.is_success, (reply.status_code, reply.text[:500])
            answer = reply.json()["choices"][0]["message"]["content"]
        row = db.execute(
            "SELECT status,engine_job,payload,error_code FROM company_agent.web_jobs "
            "WHERE owner=%s AND chat=%s AND request_id=%s",
            (owner, body["chat_id"], body["id"]),
        ).fetchone()
        assert row and row[0] == "done" and DOCKET in answer, (
            row and (row[0], row[3]),
            answer,
            self.steps,
        )
        payload = json.loads(row[2])
        assert (
            payload["nas_binding_revisions"] == [revision]
            and payload["nas_binding_revision"] == revision
        )
        assert payload["eip_binding_revision"] == generation
        assert self.steps == [
            "delegate_eip",
            "eip_query",
            "complete_assignment",
            "complete_job",
        ]
        assert len(self.reads) == 1
        assert self.reads[0]["start_date"].startswith("2026-11-20") and self.reads[0][
            "end_date"
        ].startswith("2026-11-24")
        receipt = db.execute(
            "SELECT result FROM company_agent.tool_receipts WHERE owner=%s AND job=%s AND name='eip_query'",
            (owner, row[1]),
        ).fetchone()
        assert receipt and DOCKET in receipt[0]
        assert db.execute(
            "SELECT revision FROM company_agent.eip_sources WHERE owner=%s AND job=%s",
            (owner, row[1]),
        ).fetchall() == [(generation,)]
        assert not self.downloads
        self.steps.clear()
        self.source = "nas"
        with httpx.Client(
            base_url=config["WEBUI_URL"], trust_env=False, timeout=60
        ) as client:
            turn = chat_turn(
                client,
                who,
                "company_work_assistant",
                "請讀取我本人 NAS 的 record.txt 並回報紀錄內容。",
            )
            reply = client.post("/api/chat/completions", headers=who, json=turn)
            assert reply.is_success and NAS_TEXT in reply.text, (
                reply.status_code,
                reply.text[:450],
                self.steps,
            )
        row = db.execute(
            "SELECT j.result FROM company_agent.web_jobs w JOIN company_agent.jobs j ON j.id=w.engine_job "
            "AND j.owner=w.owner WHERE w.chat=%s AND w.owner=%s AND w.status='done'",
            (turn["chat_id"], owner),
        ).fetchone()
        assert row and self.downloads == ["/home/record.txt"]
        evidence = json.loads(row[0])["sources"]
        assert any(
            item["path"] == "record.txt"
            and item["sha256"] == sha256(NAS_TEXT.encode()).hexdigest()
            for item in evidence
        ), evidence
        with httpx.Client(
            base_url=config["WEBUI_URL"], trust_env=False, timeout=60
        ) as client:
            native_calendar_jobs.check(self, db, client, owner, who, other, config)
            native_research_jobs.check(self, db, client, owner, who)
            native_agent_documents.check(self, db, client, owner, who, other)
        self.source = "eip"
        self.steps.clear()
        before = self.attempts
        prior_reads = len(self.reads)
        with httpx.Client(
            base_url=config["WEBUI_URL"], trust_env=False, timeout=60
        ) as client:
            # The owner unlinks a saved connection while Netask is returning the second inbox read.
            def revoke():
                result = client.post(
                    "/agents/nas/unlink",
                    headers={
                        **who,
                        "Origin": config["EIP_WEBUI_ORIGIN"],
                        "X-Company-Action": "1",
                    },
                    json={},
                )
                assert result.is_success and not result.json()["bound"], result.text[
                    :200
                ]

            self.server.on_read = revoke
            body = chat_turn(
                client,
                who,
                "company_work_assistant",
                "請查看我 2026-11-20 至 2026-11-24 的 EIP 收件匣。",
            )
            reply = client.post("/api/chat/completions", headers=who, json=body)
            assert DOCKET not in reply.text
        status, interrupted = db.execute(
            "SELECT status,engine_job FROM company_agent.web_jobs WHERE owner=%s AND chat=%s",
            (owner, body["chat_id"]),
        ).fetchone()
        assert status in {"failed", "needs_input", "partial", "error", "cancelled"}, (
            status,
            reply.text[:350],
        )
        assert (
            self.steps == ["delegate_eip", "eip_query"]
            and self.attempts == before + 2
            and len(self.reads) == prior_reads + 1
        )
        assert db.execute(
            "SELECT count(*) FROM company_agent.eip_sources WHERE owner=%s AND job=%s",
            (owner, interrupted),
        ).fetchone() == (0,)
        print(
            "Verified stock Agent chat with EIP inbox, HTTPS NAS, reviewed calendar draft and owner preview, WebUI-authorised search and mid-read revocation.",
            flush=True,
        )

    def check_upload(self, db, owner, who, other, config):
        import httpx
        from docx import Document

        doc = Document()
        doc.add_paragraph(WORD_TEXT)
        buffer = BytesIO()
        doc.save(buffer)
        raw = buffer.getvalue()
        with httpx.Client(
            base_url=config["WEBUI_URL"], trust_env=False, timeout=60
        ) as client:
            item = upload(
                client,
                who,
                "survey.docx",
                raw,
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            )
            current = chat_turn(
                client,
                who,
                "company_work_assistant",
                "請讀取 survey.docx 的內容。",
                [item],
            )
            for self.source in ("uploads", "history_1"):
                if self.source == "history_1":
                    current = continue_turn(
                        client, who, current, "請讀取上一則訊息附的 survey.docx。"
                    )
                self.steps.clear()
                answer = client.post("/api/chat/completions", headers=who, json=current)
                assert answer.is_success and WORD_TEXT in answer.text, (
                    answer.status_code,
                    answer.text[:420],
                    self.steps,
                )
                payload, result = db.execute(
                    "SELECT w.payload,j.result FROM company_agent.web_jobs w JOIN company_agent.jobs j "
                    "ON j.id=w.engine_job AND j.owner=w.owner WHERE w.chat=%s AND w.request_id=%s AND w.owner=%s AND w.status='done'",
                    (current["chat_id"], current["id"], owner),
                ).fetchone()
                input_data, evidence = (
                    json.loads(payload),
                    json.loads(result)["sources"],
                )
                assert len(input_data["manifest"]) == int(self.source == "uploads")
                assert any(
                    item["root"] == self.source
                    and item["path"] == "input_1.docx"
                    and item["sha256"] == sha256(raw).hexdigest()
                    for item in evidence
                ), evidence
            before = self.attempts
            foreign = upload(
                client,
                other,
                "other-survey.docx",
                raw,
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            )
            turn = chat_turn(
                client,
                who,
                "company_work_assistant",
                "請讀取 other-survey.docx。",
                [foreign],
            )
            reject = client.post("/api/chat/completions", headers=who, json=turn)
            assert reject.status_code in (403, 404, 422) and self.attempts == before, (
                reject.text[:300]
            )
            assert not db.execute(
                "SELECT EXISTS(SELECT FROM company_agent.web_jobs WHERE owner=%s AND chat=%s)",
                (owner, turn["chat_id"]),
            ).fetchone()[0]
            drawing = drawing_bytes()
            attached = upload(client, who, "site.dxf", drawing, "application/dxf")
            turn = chat_turn(
                client,
                who,
                "company_work_assistant",
                "請讀取 site.dxf 的圖面，列出圖中的 A17 文字。",
                [attached],
            )
            reply = client.post("/api/chat/completions", headers=who, json=turn)
            assert reply.is_success and CAD_TEXT in reply.text, (
                reply.status_code,
                reply.text[:500],
            )
            receipts = db.execute(
                "SELECT t.result FROM company_agent.web_jobs w JOIN company_agent.tool_receipts t ON w.owner=t.owner "
                "AND w.engine_job=t.job WHERE w.owner=%s AND w.chat=%s AND w.status='done' AND t.name='read_cad'",
                (owner, turn["chat_id"]),
            ).fetchall()
            results = [json.loads(row[0]) for row in receipts]
            assert len(results) == 2 and all(
                v["root"] == "uploads"
                and v["path"] == "input_1.dxf"
                and v["sha256"] == sha256(drawing).hexdigest()
                and v["full_drawing_verified"] is False
                for v in results
            ), results
            assert any([r["text"] for r in v["rows"]] == [CAD_TEXT] for v in results)
            native_vision_jobs.check(db, client, owner, who, other)


class NasPresentation:
    expected_steps = 5

    def __init__(self):
        self.attempts = 0

    def model_step(self, payload):
        self.attempts += 1
        assert payload["user"] == "native-subject"
        last = payload["messages"][-1]["content"]
        if self.attempts == 1:
            name, args = "delegate_knowledge", {"task": "說明指定簡報的內容。"}
        elif self.attempts in (2, 3):
            (root,) = set(
                re.findall(
                    r"nas_[0-9a-f]{8}_[0-9a-f]{16}", payload["messages"][0]["content"]
                )
            )
            start = 0
            if self.attempts == 3:
                page = json.loads(last)
                assert (
                    page["blocks"][0]["text"] == SLIDE_TEXT and page["next_start"] == 1
                )
                start = page["next_start"]
            name, args = (
                "read_file",
                {"root": root, "path": PRESENTATION, "start": start, "limit": 1},
            )
        else:
            if self.attempts == 4:
                page = json.loads(last)
                assert (
                    page["blocks"][0]["text"] == SECOND_SLIDE
                    and page["next_start"] is None
                )
                name = "complete_assignment"
            else:
                assert self.attempts == 5 and SECOND_SLIDE in last
                name = "complete_job"
            args = {
                "outcome": "completed",
                "summary": f"{SLIDE_TEXT} {SECOND_SLIDE}",
                "artifact_ids": [],
            }
        assert name in [t["function"]["name"] for t in payload["tools"]]
        return name, args

    @staticmethod
    def make_presentation(path):
        from zipfile import ZIP_STORED, ZipFile

        from PIL import Image
        from pptx import Presentation
        from pptx.util import Inches

        slides = Presentation()
        slide = slides.slides.add_slide(slides.slide_layouts[5])
        slide.shapes.title.text = SLIDE_TEXT
        picture = BytesIO()
        Image.new("RGB", (2700, 2700), "green").save(picture, format="BMP")
        slide.shapes.add_picture(picture, Inches(0), Inches(2), width=Inches(2))
        slides.slides.add_slide(
            slides.slide_layouts[5]
        ).shapes.title.text = SECOND_SLIDE
        packed = BytesIO()
        slides.save(packed)
        with ZipFile(packed) as source, ZipFile(path, "w") as deck:
            for entry in source.infolist():
                data = source.read(entry)
                if entry.filename.startswith("ppt/media/"):
                    entry.compress_type = ZIP_STORED
                deck.writestr(entry, data)

    @contextmanager
    def worker_fixture(self, worker, environment):
        import psycopg

        private = Path(environment["DATA_DIR"]).parent / "private"
        ca = make_nas_certificates(private)
        path = private / "fixture.pptx"
        self.make_presentation(path)
        assert path.stat().st_size > 20 * 1024 * 1024
        with self.serve_nas(private, 0, path) as nas:
            halfway_status = None
            expected = "正在下載 NAS 簡報（50%）"

            def observe_halfway():
                nonlocal halfway_status
                with psycopg.connect(
                    environment["COMPANY_AGENT_DATABASE_URL"],
                    autocommit=True,
                    options="-c default_transaction_read_only=on -c statement_timeout=1500",
                ) as db:
                    deadline = time.monotonic() + 12
                    while time.monotonic() < deadline:
                        row = db.execute(
                            "SELECT progress FROM company_agent.web_jobs WHERE status='running' "
                            "AND payload::jsonb->>'instruction'=%s",
                            (PRESENTATION + "內容是啥",),
                        ).fetchone()
                        halfway_status = row[0] if row else None
                        if halfway_status == expected:
                            break
                        time.sleep(0.2)

            nas.at_halfway = observe_halfway
            # The worker and the browser have independent networks but share the same
            # disposable database, NAS identity, certificate and synthetic file.
            for env in (worker, environment):
                env.update(
                    COMPANY_AGENT_NAS_URL=f"https://127.0.0.1:{nas.server_port}",
                    SSL_CERT_FILE=str(ca),
                )
            yield
            assert nas.downloads == ["/home/" + PRESENTATION]
            assert nas.range_reads == ["/home/" + PRESENTATION]
            assert halfway_status == expected, (
                "NAS progress at 50% of bytes",
                halfway_status,
            )
            print(
                "Verified live NAS download status at exactly 50% of the bytes, before release.",
                flush=True,
            )

    @staticmethod
    @contextmanager
    def serve_nas(private, port, path):
        with ThreadingHTTPServer(("127.0.0.1", port), Synology) as nas:
            tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            tls.load_cert_chain(private / "leaf.pem", private / "leaf.key")
            nas.socket = tls.wrap_socket(nas.socket, server_side=True)
            nas.files = {"/home/" + PRESENTATION: path}
            nas.downloads = []
            nas.range_reads = []
            Thread(target=nas.serve_forever, daemon=True).start()
            try:
                yield nas
            finally:
                nas.shutdown()

    def exercise(self, db, owner, who, other, config):
        import httpx

        def rejected_read(client, prompt, reason):
            turn = chat_turn(client, who, "company_work_assistant", prompt)
            denied = client.post("/api/chat/completions", headers=who, json=turn)
            assert denied.status_code == 422 and reason in denied.text, (
                denied.status_code,
                denied.text[:450],
            )
            assert not db.execute(
                "SELECT EXISTS(SELECT FROM company_agent.web_jobs WHERE chat=%s AND owner=%s)",
                (turn["chat_id"], owner),
            ).fetchone()[0]

        prompt = PRESENTATION + "內容是啥"
        private = Path(config["DATA_DIR"]).parent / "private"
        path = private / "fixture.pptx"
        port = urlsplit(config["COMPANY_AGENT_NAS_URL"]).port
        with (
            self.serve_nas(private, port, path) as nas,
            httpx.Client(
                base_url=config["WEBUI_URL"], trust_env=False, timeout=60
            ) as client,
        ):
            rejected_read(client, prompt, "上傳")
            grant = client.post(
                "/agents/nas/bind",
                headers={**who, "Origin": config["WEBUI_URL"], "X-Company-Action": "1"},
                json={
                    "account": "fixture-nas",
                    "password": "fixture-password",
                    "consent": True,
                },
            )
            assert grant.is_success and grant.json()["usable"], grant.text[:400]
            rejected_read(client, prompt + "？請覆寫原檔", "相容執行器")
            slides = chat_turn(client, who, "company_work_assistant", prompt)
            reply = client.post("/api/chat/completions", headers=who, json=slides)
            assert (
                reply.is_success
                and SLIDE_TEXT in reply.text
                and SECOND_SLIDE in reply.text
            ), (
                reply.status_code,
                reply.text[:450],
            )
            job, sources = db.execute(
                "SELECT w.id,j.result::jsonb->'sources' FROM company_agent.web_jobs w "
                "JOIN company_agent.jobs j ON (w.owner,w.engine_job)=(j.owner,j.id) "
                "WHERE w.chat=%s AND w.owner=%s AND w.status='done'",
                (slides["chat_id"], owner),
            ).fetchone()
            with path.open("rb") as src:
                expected_hash = file_digest(src, "sha256").hexdigest()
            assert any(
                s["path"] == PRESENTATION and s["sha256"] == expected_hash
                for s in sources
            ), sources
            assert client.get(f"/agents/jobs/{job}", headers=other).status_code in (
                403,
                404,
            )
            assert not nas.downloads and not nas.range_reads
        print(
            f"Verified two slide texts and SHA-256 of a {path.stat().st_size:,}-byte NAS PPTX "
            "through stock chat, owner access, missing source and unsupported overwrite.",
            flush=True,
        )
