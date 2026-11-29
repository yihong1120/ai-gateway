"""Check the installed ordinary reviewer and a Python-free Rust process using the same cases."""

import asyncio
import importlib
import json
import os
import subprocess
import sys
import threading
import unittest
from copy import deepcopy
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from itertools import product
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

WS = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(WS.parent), str(WS / "crates/eip-workbench/host")]
BIN = WS / "target/debug/review-document-calendar"
os.environ.setdefault("RUST_EIP_BIN_DIR", str(BIN.parent))


def source_data():
    return {
        "sources": [
            {
                "source_id": "S1",
                "lines": [
                    "<page 1>",
                    "發文日期：115年5月1日",
                    "監造請於115年5月9日提交報告。",
                ],
                "structural_lines": [1],
            },
            {"source_id": "S2", "lines": ["115年5月預定排程", "5月9日交付勘查紀錄。"]},
        ],
        "candidates": [
            {
                "event": {
                    "status": "current",
                    "action": "提交報告",
                    "start_date": "2026-05-09",
                    "responsible_party": "監造",
                }
            },
            {
                "event": {
                    "status": "current",
                    "action": "交付勘查紀錄",
                    "start_date": "2026-05-09",
                    "responsible_party": None,
                }
            },
        ],
    }


def check(i, sid, start, end, decision="keep", target=None):
    return {
        "index": i,
        "decision": decision,
        "target": target,
        "reason": "全文核對",
        "evidence_spans": [{"source_id": sid, "start_line": start, "end_line": end}],
    }


def reference():
    from tests.eip_webui import load_application_modules

    load_application_modules()
    importlib.import_module("tests.test_official_document_processor_pipe")
    from examples.official_document_workflow.application import (
        calendar_review,
        multi_agent,
    )
    from native_document_runtime import NativeProcessor

    old = calendar_review.review_calendar
    from tests.test_official_document_processor_pipe import PendingClarificationStore

    # Ordinary construction installs native callbacks on the canonical DocumentAgent.
    NativeProcessor(pending=PendingClarificationStore())
    installed = multi_agent.review_calendar
    assert installed.__module__ == "native_semantic_review" and old is not installed

    # Eliminate accidental Python subprocess delegation from the ordinary WebUI callback.
    async def comparisons():
        cases = 0
        values = source_data()
        events = [e["event"] for e in values["candidates"]]
        sources = {
            s["source_id"]: SimpleNamespace(
                text="\n".join(s["lines"]),
                structural_lines=s.get("structural_lines", []),
            )
            for s in values["sources"]
        }
        request = {
            "sources": [
                {
                    "source_id": sid,
                    "name": sid + ".pdf",
                    "lines": list(enumerate(s.text.splitlines(), 1)),
                }
                for sid, s in sources.items()
            ]
        }
        for sid, day, first, second, global_problem in product(
            ("S1", "S2"),
            (1, 2, 3),
            ("keep", "reject"),
            ("keep", "merge", "reject"),
            (False, True),
        ):
            answer = {
                "checks": [
                    check(0, sid, day, day, first),
                    check(1, "S2", 2, 2, second, 0 if second == "merge" else None),
                ],
                "issues": ["未能確認責任"] if global_problem else [],
            }

            def mock():
                return SimpleNamespace(
                    analyze_text=AsyncMock(return_value=deepcopy(answer))
                )

            async def invoke(fn):
                worker = mock()
                try:
                    out = await fn(worker, request, events, sources)
                except (TypeError, ValueError) as e:
                    out = type(e).__name__, str(e)
                call = worker.analyze_text.await_args
                return out, json.loads(call.args[0].text), call.kwargs

            with patch(
                "subprocess.Popen",
                side_effect=AssertionError("Python subprocess forbidden"),
            ):
                assert (await invoke(old)) == (await invoke(installed)), (
                    sid,
                    day,
                    first,
                    second,
                    global_problem,
                )
            cases += 1
        return cases

    print(
        asyncio.run(comparisons()),
        "Python/Rust semantic decisions, prompts and model inputs matched",
        flush=True,
    )
    from tests import test_eip_calendar_review as test

    test.review_calendar = installed
    suite = unittest.defaultTestLoader.loadTestsFromNames(
        [
            "tests.test_eip_calendar_review",
            "tests.test_eip_calendar_semantics",
            "tests.test_document_analysis_reuse",
        ]
    )
    from postgres_fixture import postgres

    with (
        postgres() as dsn,
        patch.dict(os.environ, {"EIP_TEST_DATABASE_URL": dsn}),
    ):
        assert unittest.TextTestRunner(verbosity=1).run(suite).wasSuccessful()


def private_http():
    # Parent enters a new empty network namespace, so :4000 cannot be the host gateway.
    expectations = []
    replies = []

    class Endpoint(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            expectations.append(
                (
                    self.path,
                    self.headers.get("Authorization"),
                    json.loads(self.rfile.read(int(self.headers["Content-Length"]))),
                )
            )
            status, body = replies.pop(0)
            data = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    server = ThreadingHTTPServer(("127.0.0.1", 4000), Endpoint)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()

    def invoke(payload, reply, expected, code=200):
        before = len(expectations)
        replies.append((code, {"output_text": json.dumps(reply, ensure_ascii=False)}))
        trace = Path("/tmp") / "review.exec"
        env = {
            "PATH": "/nonexistent",
            "OFFICIAL_DOCUMENT_LITELLM_API_KEY": "synthetic-grant",
        }
        run = subprocess.run(
            [
                "/usr/bin/strace",
                "-qq",
                "-f",
                "-e",
                "trace=execve,execveat",
                "-o",
                trace,
                BIN,
                "run",
            ],
            input=json.dumps(payload),
            text=True,
            capture_output=True,
            env=env,
            check=False,
        )
        executions = [l for l in trace.read_text().splitlines() if "execve" in l]
        assert len(executions) == 1 and str(BIN) in executions[0], executions
        assert len(expectations) == before + 1 and not replies
        assert (run.returncode == 0) == expected, run.stderr
        return json.loads(run.stdout) if expected else None

    try:
        payload = {
            "input": source_data(),
            "model": {
                "model": "gemini-fixture",
                "effort": "low",
                "tokens": 6000,
                "timeout": 2,
            },
        }
        good = {"issues": [], "checks": [check(1, "S2", 2, 2), check(0, "S1", 3, 3)]}
        assert invoke(payload, good, True)["approved"]
        path, auth, body = expectations[-1]
        assert (path, auth) == ("/v1/responses", "Bearer synthetic-grant")
        assert body["litellm_metadata"]["spend_logs_metadata"] == {
            "ai_usage_source": "official_document"
        }
        assert body["text"]["format"]["schema"]["properties"]["checks"]
        bad = deepcopy(good)
        bad["checks"][1]["evidence_spans"][0].update(start_line=2, end_line=2)
        assert [c["decision"] for c in invoke(payload, bad, True)["checks"]] == [
            "reject",
            "keep",
        ]
        bad["issues"] = ["尚未核定責任"]
        assert not invoke(payload, bad, True)["approved"]
        malformed = deepcopy(good)
        malformed["checks"][0]["evidence_spans"][0]["source_id"] = "foreign"
        invoke(payload, malformed, False)
        invoke(payload, {}, False, 503)
        print(
            "Standalone Rust multi-document review, model failure and one executable per request passed."
        )
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


if __name__ == "__main__":
    if "--isolated" in sys.argv:
        private_http()
    else:
        sys.path.insert(0, str(WS / "tests"))
        reference()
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
                "--isolated",
            ],
            check=True,
        )
