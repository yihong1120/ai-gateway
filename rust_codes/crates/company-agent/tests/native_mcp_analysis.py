"""Exercise a confirmed, paid Rust job against disposable PostgreSQL and loopback EIP/model servers."""

import io
import json
import os
import subprocess
import sys
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from urllib.parse import parse_qs
from uuid import uuid4
from zipfile import ZipFile

import psycopg
import pymupdf
from cryptography.fernet import Fernet

WS = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(WS / "tests"))
from postgres_fixture import postgres


def main():
    subprocess.run(
        [
            "cargo",
            "build",
            "--locked",
            "--manifest-path",
            WS / "Cargo.toml",
            "-p",
            "workflow-schema",
        ],
        check=True,
    )
    lines = [
        "2026-08-13",
        "WORK-178",
        "Delivery instructions for project Alpha",
        "Deliver on 2026-09-17",
    ]

    def make_pdf(source_lines):
        with pymupdf.open() as document:
            page = document.new_page()
            for i, line in enumerate(source_lines):
                page.insert_text((30, 60 + i * 22), line)
            return document.tobytes()

    pdf = make_pdf(lines)
    info_pdf = make_pdf([*lines[:3], "For information only"])

    with pymupdf.open(stream=info_pdf, filetype="pdf") as document:
        for n in range(4):
            page = document.new_page()
            for i in range(18):
                page.insert_text((30, 60 + 24 * i), f"Disposable filler {n}-{i} " + "unrelated. " * 5)
        long_pdf = document.tobytes()

    doc = dict.fromkeys(
        [
            "issued_date",
            "reference_number",
            "subject",
            "recipient",
            "handler_name",
            "handling_unit",
            "contact_phone",
            "contact_email",
            "sender_address",
            "primary_recipients",
        ]
    )
    doc.update(issued_date=lines[0], reference_number=lines[1], subject=lines[2])
    doc.update(evidence=doc.copy(), filename_subject=None, filename_keywords=[])
    seen = []
    case = "success"

    class Endpoint(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, data):
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            if self.path == "/login":
                self.reply(b'<input name="_token" value="ok">')
            else:
                assert self.path == "/fo/owned.pdf", self.path
                self.reply(long_pdf if case.startswith("long") else info_pdf if case == "no-deadline" else pdf)

        def do_POST(self):
            body = self.rfile.read(int(self.headers["Content-Length"]))
            if self.path == "/tw/findex.php":
                return self.reply(b"OK")
            if self.path == "/rpc2.php":
                form = parse_qs(body.decode())
                if form["__rpcname"] == ["Office3Login"]:
                    data = [[1], [], ["", "u125,"]]
                else:
                    assert form["__tag"] == ["flow_detail"]
                    row = [""] * 18
                    row[17] = 1
                    data = [
                        [0],
                        row,
                        [
                            "",
                            "",
                            "other.pdf" if case == "replaced" else "a.pdf",
                            "/fo/owned.pdf",
                            "",
                            "",
                            "",
                        ],
                    ]
                return self.reply(f"var data = {json.dumps(data)};".encode())
            assert self.path == "/v1/chat/completions"
            assert self.headers["Authorization"] == "Bearer fixture-personal"
            request = json.loads(body)
            assert request["user"] == "subject" and request["num_retries"] == request["max_fallbacks"] == 0
            assert request["metadata"]["spend_logs_metadata"]["ai_usage_source"] == "company_agent"
            assert request["fallbacks"] == [] and request["model"] == "fixture-profile"
            seen.append(request)
            if case == "rate-limit":
                self.send_response(429)
                self.end_headers()
                return
            if case == "interrupted":
                self.close_connection = True
                return
            if case == "revoked":
                db.execute("UPDATE mcp_grants SET enabled=false")
            if case == "cancelled":
                db.execute("UPDATE web_jobs SET cancel_requested=true WHERE id=%s", (job,))
            if len(seen) == 1:
                assert request["response_format"] == {"type": "json_object"}
                response = {
                    "calendar_operations": [
                        {
                            "operation": "add_relative_reminder",
                            "target": "single_verified_deadline",
                            "offset_days": -1,
                            "title": "確認交付",
                        }
                    ]
                }
                if case == "no-deadline" or case.startswith("long"):
                    response = {}
                if case == "clarify":
                    response = {
                        "needs_clarification": True,
                        "clarification": "請指定附件用途。",
                    }
            elif "逐段證據索引" in request["messages"][0]["content"]:
                data = json.loads(request["messages"][1]["content"].split("\n", 1)[1].rsplit("\n", 1)[0])
                chunks = data["fragments"]
                assert data["manifest"]["fragment_count"] == len(chunks)
                response = {
                    "read_count": len(chunks),
                    "first_id": chunks[0]["id"],
                    "last_id": chunks[-1]["id"],
                    "uncertain": False,
                    "keep_ranges": [[i, i] for i, f in enumerate(chunks, 1) if "Disposable filler" not in f["text"]],
                }
            elif len(seen) == 2 or case == "no-deadline" or case.startswith("long"):
                text = request["messages"][1]["content"].split("\n", 1)[1].rsplit("\n", 1)[0]
                sources = json.loads(text)["sources"]
                idx = next(
                    i for i, line in sources[0]["lines"] if "Deliver on" in line or "For information only" in line
                )
                ref = [{"source_id": "S1", "start_line": idx, "end_line": idx}]
                evidence = {
                    field: (ref if field in ("action", "title", "start_date", "end_date", "relevance") else [])
                    for field in [
                        "title",
                        "action",
                        "project_name",
                        "location",
                        "responsible_party",
                        "relevance",
                        "start_date",
                        "start_time",
                        "end_date",
                        "end_time",
                        "anchor_date",
                    ]
                }
                event = dict.fromkeys(
                    [
                        "project_name",
                        "location",
                        "responsible_party",
                        "start_time",
                        "end_time",
                    ]
                )
                event.update(
                    status="current",
                    title="Deliver",
                    action="Deliver",
                    start_date="2026-09-17",
                    end_date="2026-09-17",
                    evidence_spans=evidence,
                    description_spans=ref,
                )
                response = {
                    "calendar_contract_version": 2,
                    "group_status": "related",
                    "read_source_ids": ["S1"],
                    "primary_source_id": "S1",
                    "events": [] if case == "no-deadline" or case.startswith("long") else [event],
                    "document": doc,
                }
            else:
                assert len(seen) == 3
                projected = json.loads(request["messages"][1]["content"].split("\n", 1)[1].rsplit("\n", 1)[0])
                response = {
                    "checks": [
                        {
                            "index": 0,
                            "decision": "keep",
                            "target": None,
                            "reason": "Deadline in attachment",
                            "evidence_spans": projected["events"][0]["evidence_spans"]["action"],
                        }
                    ],
                    "issues": [],
                }
            result = {
                "choices": [
                    {
                        "finish_reason": "stop",
                        "message": {
                            "role": "assistant",
                            "content": json.dumps(response),
                        },
                    }
                ],
                "usage": {"total_tokens": 12},
            }
            self.reply(json.dumps(result).encode())

    with ExitStack() as stack:
        root = Path(stack.enter_context(TemporaryDirectory()))
        dsn = stack.enter_context(postgres())
        server = ThreadingHTTPServer(("127.0.0.1", 0), Endpoint)
        stack.callback(server.server_close)
        stack.callback(server.shutdown)
        Thread(target=server.serve_forever, daemon=True).start()
        account_key = Fernet.generate_key()
        key = root / "eip.key"
        key.write_bytes(account_key)
        key.chmod(0o600)
        state = root / "company_agent"
        state.mkdir(mode=0o700)
        checkpoint = state / "checkpoint.key"
        checkpoint.write_bytes(os.urandom(32))
        checkpoint.chmod(0o600)
        config = root / "agent.json"
        config.write_text(
            json.dumps(
                {
                    "orchestration_mode": "chat",
                    "model_profiles": {
                        "economy": {
                            "model": "fixture-profile",
                            "description": "fixture",
                        }
                    },
                }
            )
        )
        job = str(uuid4())
        env = dict(
            os.environ,
            DATABASE_URL=dsn,
            EIP_DATABASE_URL=dsn,
            COMPANY_AGENT_DATABASE_URL=dsn,
            COMPANY_AGENT_DB_SCHEMA="company_agent",
            EIP_DB_SCHEMA="eip",
            DATA_DIR=str(root),
            EIP_AUTOMATION_KEY_FILE=str(key),
            COMPANY_AGENT_CONFIG=str(config),
            COMPANY_MCP_ENABLED="true",
            COMPANY_MCP_EIP_TRANSPORT_ACKNOWLEDGED="true",
            COMPANY_MCP_ORIGIN="https://fixture.example",
            COMPANY_MCP_ISSUER="https://issuer.example",
            COMPANY_MCP_CLIENTS="client",
            TEST_MCP_JOB=job,
            TEST_EIP_PORT=str(server.server_port),
            OPENAI_API_BASE_URLS=f"http://127.0.0.1:{server.server_port}/v1",
            OPENAI_API_KEYS="fixture-personal",
            OFFICIAL_DOCUMENT_LITELLM_API_KEY="must-never-be-used",
        )
        for service in ("agent", "eip"):
            subprocess.run(
                [WS / "target/debug/workflow-schema", service, "upgrade"],
                env=env,
                check=True,
            )
        db = stack.enter_context(psycopg.connect(dsn, autocommit=True))
        db.execute('CREATE TABLE public."user"(id text,role text,oauth jsonb)')
        db.execute(
            "INSERT INTO public.\"user\" VALUES('owner','user',%s)",
            (json.dumps({"oidc": {"sub": "subject"}}),),
        )
        db.execute("CREATE TABLE public.function(id text,type text,is_active bool,valves jsonb)")
        db.execute("INSERT INTO public.function VALUES('official_document_processor','pipe',true,'{}')")
        secret = Fernet(account_key).encrypt(
            json.dumps(
                {
                    "owner": "owner",
                    "value": {"account": "fixture", "password": "fixture"},
                }
            ).encode()
        )
        db.execute(
            "INSERT INTO eip.accounts(owner,identity,generation,enabled,secret,next_run) VALUES('owner','125','saved',true,%s,0)",
            (secret,),
        )
        db.execute("SET search_path=company_agent")
        db.execute("INSERT INTO mcp_grants VALUES ('owner','client',true,'r',extract(epoch FROM clock_timestamp()))")
        db.execute(
            """INSERT INTO mcp_workspaces VALUES('space','owner','subject','client','r','{"eip_generation":"saved","nas_revisions":[]}',0)"""
        )
        handle = uuid4().hex
        op = {
            "handles": [handle],
            "instruction": "請處理並建立前一天提醒",
            "model_profile": "economy",
        }
        db.execute(
            "INSERT INTO mcp_operations VALUES('approval','owner','client','space','request','digest',%s,%s,0)",
            (json.dumps(op), job),
        )
        payload = dict(
            op,
            operation="mcp_analysis",
            workspace="space",
            mcp_client="client",
            eip_binding_revision="saved",
            nas_binding_revisions=[],
        )
        db.execute(
            "INSERT INTO web_jobs(id,owner,subject,chat,kind,status,request_id,request_hash,payload,progress,created) VALUES(%s,'owner','subject','mcp:client','mcp_analysis','queued','approval','digest',%s,'',0)",
            (job, json.dumps(payload)),
        )
        source = {
            "kind": "attachment",
            "doc": {"id": "91", "folder": "inbox"},
            "attachment": {"name": "a.pdf", "url": "/fo/owned.pdf"},
        }
        db.execute(
            "INSERT INTO eip_sources VALUES('owner','space',%s,'saved',%s)",
            (handle, json.dumps(source)),
        )

        def run():
            subprocess.run(
                [
                    "cargo",
                    "test",
                    "--locked",
                    "--no-default-features",
                    "--manifest-path",
                    WS / "Cargo.toml",
                    "-p",
                    "company-agent",
                    "--bin",
                    "company-agent-worker",
                    "native_paid_mcp_fixture",
                    "--",
                    "--ignored",
                ],
                env=env,
                check=True,
            )

        run()
        status, result = db.execute("SELECT status,result::jsonb FROM jobs WHERE id=%s", (job,)).fetchone()
        assert status == "done" and result["has_deadlines"], (status, result)
        files = {
            name.rsplit(".", 1)[1]: bytes(data)
            for name, data in db.execute("SELECT name,data FROM artifacts WHERE owner='owner' AND job=%s", (job,))
        }
        assert files["pdf"] == pdf and ZipFile(io.BytesIO(files["docx"])).testzip() is None
        csv = files["csv"].decode("utf-8-sig")
        assert "2026/09/16" in csv and "2026/09/17" in csv and "確認交付" in csv
        assert db.execute(
            "SELECT csv_format FROM eip_calendar_sources WHERE owner='owner' AND job=%s",
            (job,),
        ).fetchone() == ("netask-urlencoded-v1",)
        assert len(seen) == 3 and db.execute(
            "SELECT count(*) FROM tool_receipts WHERE job=%s AND result IS NOT NULL",
            (job,),
        ).fetchone() == (3,)
        for case, expected_calls in (
            ("cached", 1),
            ("clarify", 1),
            ("no-deadline", 3),
            ("long", None),
            ("long-replay", 1),
            ("replaced", 0),
            ("revoked", 1),
            ("rate-limit", 1),
            ("interrupted", 1),
            ("cancelled", 1),
        ):
            seen.clear()
            job = str(uuid4())
            env.update(TEST_MCP_JOB=job)
            db.execute(
                "UPDATE public.function SET valves=%s",
                (json.dumps({"cloud_ocr_text_max_input_characters": 2000}) if case.startswith("long") else "{}",),
            )
            db.execute("UPDATE mcp_grants SET enabled=true")
            db.execute(
                "INSERT INTO mcp_operations VALUES(%s,'owner','client','space',%s,'digest',%s,%s,0)",
                (case, case, json.dumps(op), job),
            )
            db.execute(
                "INSERT INTO web_jobs(id,owner,subject,chat,kind,status,request_id,request_hash,payload,progress,created) VALUES(%s,'owner','subject','mcp:client','mcp_analysis','queued',%s,'digest',%s,'',0)",
                (job, case, json.dumps(payload)),
            )
            run()
            if case.startswith("long"):
                assert db.execute("SELECT status FROM web_jobs WHERE id=%s", (job,)).fetchone() == ("done",), (
                    case,
                    len(seen),
                )
                (pdf_data,) = db.execute(
                    "SELECT data FROM artifacts WHERE job=%s AND name LIKE '%%.pdf'", (job,)
                ).fetchone()
                assert bytes(pdf_data) == long_pdf
                assert (
                    len(seen) == 1
                    if case == "long-replay"
                    else sum("逐段證據索引" in r["messages"][0]["content"] for r in seen) > 1
                )
                if case == "long":
                    assert "all_windows_read_verbatim_passages" in seen[-1]["messages"][1]["content"]
                continue
            if case in ("cached", "clarify", "no-deadline"):
                assert len(seen) == expected_calls, (case, len(seen))
                expected_status = "needs_input" if case == "clarify" else "done"
                assert db.execute("SELECT status FROM web_jobs WHERE id=%s", (job,)).fetchone() == (
                    expected_status,
                ), case
                assert db.execute("SELECT count(*) FROM artifacts WHERE job=%s", (job,)).fetchone() == (
                    {"cached": 3, "clarify": 0, "no-deadline": 2}[case],
                ), case
                if case == "no-deadline":
                    assert "correction" in seen[-1]["messages"][1]["content"]
                    assert db.execute(
                        "SELECT result::jsonb->'has_deadlines' FROM jobs WHERE id=%s",
                        (job,),
                    ).fetchone() == (False,)
                continue
            assert db.execute("SELECT status FROM web_jobs WHERE id=%s", (job,)).fetchone() == (
                ("cancelled" if case == "cancelled" else "error"),
            ), case
            assert db.execute("SELECT count(*) FROM artifacts WHERE job=%s", (job,)).fetchone() == (0,), case
            assert len(seen) == expected_calls, (case, len(seen))
            assert db.execute(
                "SELECT coalesce(sum(attempts),0) FROM model_attempts WHERE job=%s",
                (job,),
            ).fetchone() == (expected_calls,), case
            assert db.execute("SELECT result::jsonb->'resumable' FROM jobs WHERE id=%s", (job,)).fetchone() == (
                False,
            ), case
        print(
            "Replaced sources, revoked grants, rate limits, ambiguous disconnects and cancellation passed without replay."
        )
        print(
            "Native paid MCP fixture passed planning, analysis, independent review, deduplicated delivery and verified calendar reminders."
        )


if __name__ == "__main__":
    main()
