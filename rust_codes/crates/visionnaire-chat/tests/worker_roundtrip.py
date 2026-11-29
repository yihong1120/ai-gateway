"""Normal private HTTP → saved room → durable paid job → worker publication → room readback."""

from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import socket
import subprocess
import threading
import time
import urllib.request
from uuid import uuid4


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def exercise(binaries, db, root, env, sign):
    calls = []
    answer = "測試成功，狀態已儲存。"

    class Model(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            value = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert (
                self.path == "/v1/chat/completions"
                and self.headers["authorization"] == "Bearer stack-test"
            )
            assert (
                value["user"] == "stack-subject"
                and value["metadata"]["spend_logs_metadata"]["ai_usage_source"]
                == "company_agent"
            )
            assert value["tool_choice"] == "required" and value["num_retries"] == 0
            calls.append(value)
            data = {
                "choices": [
                    {
                        "message": {
                            "role": "assistant",
                            "content": None,
                            "tool_calls": [
                                {
                                    "id": "test-call",
                                    "type": "function",
                                    "function": {
                                        "name": "complete_job",
                                        "arguments": json.dumps(
                                            {
                                                "outcome": "completed",
                                                "summary": answer,
                                                "artifact_ids": [],
                                                "missing_inputs": [],
                                            }
                                        ),
                                    },
                                }
                            ],
                        },
                        "finish_reason": "tool_calls",
                    }
                ],
                "usage": {
                    "prompt_tokens": 14,
                    "completion_tokens": 7,
                    "total_tokens": 21,
                },
                "model": "stack-test-model",
            }
            body = json.dumps(data).encode()
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ExitStack() as stack:
        model = ThreadingHTTPServer(("127.0.0.1", 0), Model)
        thread = threading.Thread(target=model.serve_forever, daemon=True)
        thread.start()
        stack.callback(model.server_close)
        stack.callback(thread.join)
        stack.callback(model.shutdown)
        db.execute(
            "INSERT INTO \"user\" VALUES('native-room-owner','admin',%s)",
            ('{"oidc":{"sub":"stack-subject"}}',),
        )
        db.execute("ALTER TABLE chat_message ADD COLUMN status_history json")
        settings = dict(
            env,
            COMPANY_AGENT_DATABASE_URL=env["DATABASE_URL"],
            OPENAI_API_BASE_URLS=f"http://127.0.0.1:{model.server_port}/v1",
            OPENAI_API_KEYS="stack-test",
            COMPANY_AGENT_MODEL="stack-test-model",
            COMPANY_AGENT_CONFIG=str(root / "worker.json"),
        )
        (root / "worker.json").write_text('{"orchestration_mode":"chat"}')
        subprocess.run(
            [binaries / "workflow-schema", "agent", "init-keys"],
            env=settings,
            check=True,
        )
        public, private = port(), port()
        service = subprocess.Popen(
            [
                binaries / "openwebui-listener",
                "--browser-port",
                str(public),
                "--private-port",
                str(private),
                "--host-port",
                str(model.server_port),
                "--private-host-port",
                env["RUST_VISIONNAIRE_CHAT_LISTEN"].rsplit(":", 1)[1],
            ],
            env=settings,
        )

        def stop():
            if service.poll() is None:
                service.terminate()
            service.wait(timeout=6)

        stack.callback(stop)
        for _ in range(80):
            try:
                with socket.create_connection(("127.0.0.1", private), timeout=0.1):
                    break
            except OSError:
                time.sleep(0.05)
        token = sign("stack-subject")

        def call(method, path, payload=None):
            request = urllib.request.Request(
                f"http://127.0.0.1:{private}/api/visionnaire/chat/v1" + path,
                data=json.dumps(payload).encode() if payload is not None else None,
                method=method,
                headers={
                    "Authorization": "Bearer " + token,
                    "Content-Type": "application/json",
                },
            )
            with urllib.request.urlopen(request, timeout=10) as reply:
                return json.load(reply)

        room = call("POST", "/chats", {})["id"]
        message = {"request_id": str(uuid4()), "content": "請回覆本機測試是否已完成。"}
        job = call("POST", f"/chats/{room}/messages", message)["job_id"]
        assert call("POST", f"/chats/{room}/messages", message)["job_id"] == job
        subprocess.run(
            [binaries / "company-agent-worker", "--native-only", "--drain"],
            env=settings,
            check=True,
            timeout=40,
        )
        assert len(calls) == 1 and calls[0]["model"] == "stack-test-model"
        reply = call("GET", f"/jobs/{job}")
        assert reply["status"] == "done" and reply["answer"] == answer, reply
        saved = call("GET", f"/chats/{room}")["messages"][-1]
        assert (
            saved["id"]
            and saved["job_id"] == job
            and saved["done"]
            and saved["content"] == answer
        ), saved
        row = db.execute(
            "SELECT w.chat_version=w.chat_delivered_version, m.attempts, c.body FROM company_agent.web_jobs w JOIN company_agent.model_attempts m ON m.job=w.engine_job JOIN company_agent.rust_agent_chat_v1 c ON c.job=m.job AND c.owner=w.owner WHERE w.id=%s",
            (job,),
        ).fetchone()
        assert row[:2] == (True, 1) and answer.encode() not in row[2]
    print(
        "Signed private listener → Visionnaire room → native worker → one billed mock completion → encrypted checkpoint and owner-visible WebUI answer passed."
    )
