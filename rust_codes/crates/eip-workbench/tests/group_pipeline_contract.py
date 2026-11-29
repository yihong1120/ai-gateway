"""Native EIP group analyst on real files against disposable PostgreSQL, Paddle and Responses."""

import base64
from copy import deepcopy
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
from pathlib import Path
import re
import subprocess
import sys
import threading
from zipfile import ZipFile
import pymupdf
from PIL import Image
from jsonschema import Draft202012Validator

WS = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(WS.parent), str(WS / "tests")]
from postgres_fixture import postgres
from examples.official_document_workflow.runtime import (
    WorkflowSettings,
    WorkflowResources,
)
from examples.official_document_workflow.domain.calendar.contracts import (
    GROUP_ANALYSIS_SCHEMA,
    model_request_schema,
)
from examples.official_document_workflow.application.prompts import group_prompt
from examples.official_document_workflow.application.group_processing import (
    parse_group_document,
)
from examples.official_document_workflow.services.rendering import DocumentRendering
from types import SimpleNamespace
from tests.test_official_document_processor_pipe import PIPE_MODULE


def main(binary):
    root = Path("/tmp/group-data")
    root.mkdir()
    import shutil

    binary = str(shutil.copy2(binary, root / "operation-test"))
    primary = pymupdf.open()
    page = primary.new_page()
    for i, t in enumerate(
        ["2026-08-13", "WORK-178", "Delivery instructions for project Alpha"]
    ):
        page.insert_text((30, 60 + i * 22), t)
    primary.save(root / "primary.pdf")
    scan = pymupdf.open()
    image = io.BytesIO()
    Image.new("RGB", (30, 30), "white").save(image, "PNG")
    scan.new_page().insert_image(pymupdf.Rect(10, 10, 70, 70), stream=image.getvalue())
    scan.save(root / "scan.pdf")
    nullable = [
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
    doc = {k: None for k in nullable}
    doc.update(
        issued_date="2026-08-13",
        reference_number="WORK-178",
        subject="Delivery instructions for project Alpha",
    )
    doc.update(evidence=deepcopy(doc), filename_subject=None, filename_keywords=[])
    payload = {
        "calendar_contract_version": 2,
        "group_status": "related",
        "read_source_ids": ["S1", "S2"],
        "primary_source_id": "S1",
        "events": [],
        "document": doc,
    }
    Draft202012Validator(GROUP_ANALYSIS_SCHEMA).validate(payload)
    model = []
    models = []
    ocr = []

    class Endpoint(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if self.server.server_port == 4000:
                models.append(body)
                assert (
                    self.path == "/v1/responses"
                    and self.headers["Authorization"] == "Bearer test-grant"
                    and model
                )
                status, out = model.pop(0)
                data = {"output_text": json.dumps(out)}
            else:
                assert base64.b64decode(body["file"]).startswith(b"%PDF")
                spotting = body.get("promptLabel") == "spotting"
                ocr.append(spotting)
                result = {
                    "height": 300,
                    "width": 200,
                    "page_index": 0,
                    "parsing_res_list": [
                        {
                            "block_content": "Attachment field visit summary",
                            "block_polygon_points": [
                                [5, 5],
                                [150, 5],
                                [150, 20],
                                [5, 20],
                            ],
                        }
                    ],
                    "spotting_res": {
                        "rec_texts": ["Attachment field visit summary"],
                        "rec_polys": [[[5, 5], [150, 5], [150, 20], [5, 20]]],
                    },
                }
                data = {
                    "errorCode": 0,
                    "result": {"layoutParsingResults": [{"prunedResult": result}]},
                }
                status = 200
            raw = json.dumps(data).encode()
            self.send_response(status)
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

    servers = [ThreadingHTTPServer(("127.0.0.1", port), Endpoint) for port in (4000, 0)]
    for s in servers:
        threading.Thread(target=s.serve_forever, daemon=True).start()
    try:
        with postgres() as dsn:
            resources = WorkflowResources(
                WorkflowSettings(dsn, "eip_group", root / "key")
            )
            registry = resources.analysis_results
            _ = registry.store
            valves = {
                "paddleocr_vl_base_url": f"http://127.0.0.1:{servers[1].server_port}"
            }

            def invoke(owner="alice", job="first", deny=0, events=20):
                spec = {
                    "owner": owner,
                    "job": job,
                    "deny_at": deny,
                    "valves": dict(valves, cloud_max_events=events),
                }
                Path("/tmp/attempt.json").write_text(json.dumps(spec))
                env = {
                    "PATH": "/usr/bin",
                    "TEST_DATABASE_URL": dsn,
                    "OFFICIAL_DOCUMENT_LITELLM_API_KEY": "test-grant",
                }
                p = subprocess.run(
                    [
                        "/usr/bin/strace",
                        "-f",
                        "-qq",
                        "-e",
                        "execve",
                        "-o",
                        "/tmp/execs",
                        binary,
                        "--ignored",
                        "--exact",
                        "document_operation",
                        "--nocapture",
                    ],
                    env=env,
                    capture_output=True,
                    text=True,
                )
                assert p.returncode == 0, (p.stdout, p.stderr)
                execs = set(
                    re.findall(r'execve\("([^"]+)"', Path("/tmp/execs").read_text())
                )
                assert execs <= {
                    binary,
                    *(
                        "/usr/bin/" + s
                        for s in (
                            "pdfinfo",
                            "pdftotext",
                            "pdfimages",
                            "pdftoppm",
                            "pdfseparate",
                            "pdfunite",
                        )
                    ),
                }, execs
                return json.loads(Path("/tmp/attempt-result.json").read_text())

            model.append((200, payload))
            result = invoke()
            assert "error" not in result, result
            assert all(k in ocr for k in [True, False]), ocr
            assert len(models) == 1 and not model
            request = models[0]
            assert request["text"]["format"]["schema"] == model_request_schema(
                GROUP_ANALYSIS_SCHEMA
            )
            assert request["input"][0]["content"][0]["text"] == group_prompt(20)
            assert request["litellm_metadata"]["spend_logs_metadata"] == {
                "ai_usage_source": "official_document",
                "ai_usage_subject": "oidc-alice",
            }
            message = (
                request["input"][1]["content"][0]["text"]
                .split("\n", 1)[1]
                .rsplit("\n", 1)[0]
            )
            assert "Private account" not in message
            parsed = json.loads(message)
            assert [s["name"] for s in parsed["sources"]] == ["S1.pdf", "S2.pdf"]
            assert "Attachment field visit summary" in message
            hashes = [
                hashlib.file_digest((root / f).open("rb"), "sha256").hexdigest()
                for f in ("primary.pdf", "scan.pdf")
            ]
            key = registry.key(
                "document-group",
                hashes,
                "paddle_layout_ocr",
                message,
                group_prompt(20),
                GROUP_ANALYSIS_SCHEMA,
                None,
                (
                    "document-service",
                    "http://127.0.0.1:4000/v1",
                    "gemini-3.8-flash",
                    "low",
                    3000,
                ),
            )

            def duplicate():
                raise AssertionError("duplicate paid request")

            assert registry.get_or_compute(key, duplicate) == payload
            assert (
                invoke(owner="bob", job="second")["doc"] == result["doc"]
                and len(models) == 1
            )
            with registry.store.db() as db:
                uses = db.execute(
                    "SELECT owner,job FROM document_analysis_uses WHERE key=%s ORDER BY owner",
                    (key,),
                ).fetchall()
                assert [(r["owner"], r["job"]) for r in uses] == [
                    ("alice", "first"),
                    ("bob", "second"),
                ]
            assert (
                invoke(owner="other", deny=1)["error"] == "source grant denied"
                and len(models) == 1
            )
            # A waiting producer's grant can disappear before dispatch.
            assert (
                invoke(owner="revoked", deny=3, events=19)["error"]
                == "source grant denied"
                and len(models) == 1
            )
            with registry.store.db() as db:
                failed = db.execute(
                    "SELECT state,extract(epoch from expires_at-now()) AS ttl FROM document_analysis_results WHERE state='failed'"
                ).fetchone()
                assert failed and failed["ttl"] > 0, failed
            observed = invoke(events=19)
            assert "稍早未完成" in observed["error"] and len(models) == 1, (
                observed,
                len(models),
            )
            pipe = PIPE_MODULE.Pipe()
            source_map = {
                s["source_id"]: SimpleNamespace(text="\n".join(s["lines"]))
                for s in result["sources"]
            }
            _, official = parse_group_document(pipe, payload, source_map)
            for i, (src, kind, name) in enumerate(result["output"]):
                idx = i // 2
                expected = DocumentRendering().pdf_filename(
                    official, suffix="" if idx == 0 else "_檔案02"
                )
                if kind == "document_docx":
                    assert name == expected[:-4] + ".docx"
                    with ZipFile(root / f"out{i}") as archive:
                        assert "word/document.xml" in archive.namelist()
                else:
                    assert (
                        name == expected
                        and (root / f"out{i}").read_bytes()
                        == (root / ("primary.pdf", "scan.pdf")[idx]).read_bytes()
                    )
            uncertain = deepcopy(payload)
            uncertain.update(group_status="needs_review", primary_source_id=None)
            model.append((200, uncertain))
            assert "唯一主公文" in invoke(events=18)["error"]
            assert "唯一主公文" in invoke(events=18)["error"] and len(models) == 2
            wrong = deepcopy(payload)
            wrong["document"]["evidence"]["subject"] = "Attachment field visit summary"
            model.append((200, wrong))
            assert "source evidence" in invoke(events=17)["error"]
            model.append((503, {}))
            assert "未交付有效" in invoke(events=16)["error"]
            assert "尚待核對" in invoke(events=16)["error"] and len(models) == 4
            print(
                "Native PDF + scanned attachment to grounded PDF/DOCX, schema & canonical paid key, authorization, cross-worker reuse and unknown replay passed."
            )
    finally:
        for s in servers:
            s.shutdown()
            s.server_close()


if __name__ == "__main__":
    if "--sandbox" in sys.argv:
        main(sys.argv[-1])
    else:
        build = subprocess.run(
            [
                "cargo",
                "test",
                "--locked",
                "--offline",
                "-p",
                "document-workflow",
                "--features",
                "semantic,catalog",
                "--test",
                "group_pipeline",
                "--no-run",
                "--message-format=json",
            ],
            cwd=WS,
            capture_output=True,
            text=True,
        )
        assert build.returncode == 0, build.stderr
        binary = next(
            v["executable"]
            for line in build.stdout.splitlines()
            if (v := json.loads(line)).get("executable")
            and v["target"]["name"] == "group_pipeline"
        )
        subprocess.run(
            [
                "bwrap",
                "--unshare-net",
                "--die-with-parent",
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
                "/tmp",
                sys.executable,
                __file__,
                "--sandbox",
                binary,
            ],
            check=True,
        )
