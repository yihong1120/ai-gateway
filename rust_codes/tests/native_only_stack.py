"""Drive stock WebUI's public chat endpoint through a Rust provider and a Rust-only worker."""

import json
import os
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import NamedTemporaryFile
from threading import Event, Thread
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlsplit
from urllib.request import Request, urlopen
from uuid import uuid4

from composed_host import BIN as DEBUG_BIN
from composed_host import main as in_namespace
from composed_services import service_sections
from native_bound_jobs import BoundAgent, NasPresentation
from native_document_jobs import MODEL as DOCUMENT
from native_document_jobs import (
    chat_turn,
    check_document_fifo,
    document_jobs,
    start_document_model,
)

HERE = Path(__file__).resolve()
BIN = Path(os.environ["RUST_EIP_BIN_DIR"]) if "--child" in sys.argv else DEBUG_BIN
AGENT = "company_work_assistant"
ANSWER = "請提供會議日期。"


from native_cad_jobs import CadDelivery
from native_office_jobs import OfficeDelivery
from native_specialist_jobs import SpecialistOffice
from native_revision_jobs import WordRevision
from native_statistics_jobs import StatisticsDelivery
from native_workbook_jobs import WorkbookEdit
from native_report_jobs import CalculatedReport

from native_federation_jobs import FederationCase
from native_folder_jobs import FolderPublication
from native_parallel_nas_jobs import ParallelNasReads

SCENARIOS = {
    "--parallel-nas-agent": ParallelNasReads,
    "--nas-slides-agent": NasPresentation,
    "--federation-agent": FederationCase,
    "--folder-agent": FolderPublication,
    "--cad-agent": CadDelivery,
    "--office-agent": OfficeDelivery,
    "--specialist-agent": SpecialistOffice,
    "--revision-agent": WordRevision,
    "--statistics-agent": StatisticsDelivery,
    "--workbook-agent": WorkbookEdit,
    "--report-agent": CalculatedReport,
}


def external_mode():
    return next((flag for flag in ["--upload-agent", *SCENARIOS] if flag in sys.argv), None)


def request(port, path, *, data=None, headers=None, expected=200, expect_headers=None):
    req = Request(f"http://127.0.0.1:{port}{path}", headers=headers or {})
    if data is not None:
        req.data = json.dumps(data).encode()
        req.add_header("content-type", "application/json")
    try:
        resp = urlopen(req, timeout=30)
    except HTTPError as ex:
        resp = ex
    with resp:
        body = resp.read()
        assert resp.status == expected, (path, resp.status, body[:400])
        for key, value in (expect_headers or {}).items():
            assert resp.headers.get(key) == value
        return body


def wait_for(process, port, path, *, headers=None):
    deadline = time.monotonic() + 75
    while time.monotonic() < deadline:
        assert process.poll() is None, "service exited"
        try:
            if body := request(port, path, headers=headers):
                return body
        except (URLError, TimeoutError, AssertionError, ConnectionError):
            time.sleep(0.1)
    raise AssertionError(f"service on {port} did not become ready")


@contextmanager
def process(command, **kw):
    with subprocess.Popen(command, **kw) as child:
        try:
            yield child
        finally:
            child.terminate()
            child.wait(timeout=30)


def check_paid_confirmation(db, owner, token, who, config):
    operation = uuid4().hex
    db.execute(
        "INSERT INTO company_agent.mcp_operations(id,owner,client,workspace,request_id,digest,payload,created) VALUES(%s,%s,'fixture','workspace','prepared','digest',%s,1)",
        (
            operation,
            owner,
            json.dumps(
                {
                    "instruction": "分析測試附件",
                    "model_profile": "default",
                    "handles": [uuid4().hex],
                }
            ),
        ),
    )
    approval_path = "/agents/mcp/operations/" + operation
    status = json.loads(request(18080, approval_path, headers=who))
    assert status["status"] == "awaiting_personal_confirmation"
    browser_headers = {
        "Cookie": "token=" + token,
        "Origin": config["COMPANY_MCP_ORIGIN"],
        "X-Company-Action": "1",
    }
    request(
        18080,
        approval_path + "/start",
        headers=browser_headers,
        data={"confirm": True},
        expected=409,
    )
    assert db.execute(
        "SELECT web_job FROM company_agent.mcp_operations WHERE id=%s", (operation,)
    ).fetchone() == (None,)
    assert not db.execute(
        "SELECT EXISTS(SELECT FROM company_agent.web_jobs)"
    ).fetchone()[0]


def check_agent_turns(db, owner, who, secret, recorded, model_started, release_model):
    # Use the actual public route which constructs the per-connection headers from the verified user.
    room, user_id, reply = map(str, (uuid4(), uuid4(), uuid4()))
    prompt = "請協助排定會議日期"
    turn = {
        "id": user_id,
        "role": "user",
        "content": prompt,
        "parentId": None,
        "timestamp": int(time.time()),
    }
    history = {"messages": {user_id: turn}, "currentId": user_id}
    db.execute(
        "INSERT INTO chat(id,user_id,title,chat,created_at,updated_at,archived) VALUES (%s,%s,'Native',%s,1,1,false)",
        (room, owner, json.dumps({"history": history})),
    )
    db.execute(
        "INSERT INTO chat_message(id,chat_id,user_id,role,content,created_at,updated_at) VALUES (%s,%s,%s,'user',%s,1,1)",
        (room + "-" + user_id, room, owner, json.dumps(prompt)),
    )
    assert any(
        m["id"] == AGENT
        for m in json.loads(request(18080, "/api/models", headers=who))["data"]
    )
    body = {
        "model": AGENT,
        "chat_id": room,
        "id": reply,
        "user_message": turn,
        "messages": [{"role": "user", "content": prompt}],
        "stream": False,
    }
    from native_chat_progress import check_streaming_turn

    check_streaming_turn(body, who, ANSWER, model_started, release_model)
    row = db.execute(
        "SELECT owner,subject,status,payload FROM company_agent.web_jobs WHERE chat=%s",
        (room,),
    ).fetchone()
    assert (
        row[:3] == (owner, "native-subject", "needs_input")
        and json.loads(row[3])["instruction"] == prompt
    ), row[:3]
    assert len(recorded) == 1 and recorded[0]["user"] == "native-subject"
    backend = {
        "Authorization": "Bearer " + secret,
        "X-Company-WebUI-User": owner,
        "X-Company-WebUI-Chat": room,
        "X-Company-WebUI-Task": "",
        "X-Company-WebUI-Message": reply,
        "X-Company-WebUI-User-Message": user_id,
    }
    replay = request(
        18082,
        "/v1/chat/completions",
        data={
            "model": AGENT,
            "messages": [{"role": "user", "content": "untrusted prompt"}],
            "stream": True,
        },
        headers=backend,
    ).decode()
    assert "[DONE]" in replay and ANSWER in replay and len(recorded) == 1
    task = json.loads(
        request(
            18082,
            "/v1/chat/completions",
            data={"model": AGENT},
            headers={**backend, "X-Company-WebUI-Task": "title_generation"},
        )
    )
    assert (
        task["choices"][0]["message"]["content"] == "公司工作助理"
        and len(recorded) == 1
    )
    missing_task = dict(backend)
    del missing_task["X-Company-WebUI-Task"]
    request(
        18082,
        "/v1/chat/completions",
        data={"model": AGENT},
        headers=missing_task,
        expected=422,
    )
    # WebUI clients save the branch before requesting the next completion.
    db.execute(
        "INSERT INTO chat_message(id,chat_id,user_id,role,parent_id,content,created_at,updated_at) VALUES(%s,%s,%s,'assistant',%s,%s,2,2) ON CONFLICT(id) DO NOTHING",
        (room + "-" + reply, room, owner, user_id, json.dumps(ANSWER)),
    )

    def next_turn(prompt, parent):
        head, new_reply = str(uuid4()), str(uuid4())
        item = {
            "id": head,
            "parentId": parent,
            "role": "user",
            "content": prompt,
            "timestamp": int(time.time()),
        }
        db.execute(
            "INSERT INTO chat_message(id,chat_id,user_id,role,parent_id,content,created_at,updated_at) VALUES(%s,%s,%s,'user',%s,%s,3,3)",
            (room + "-" + head, room, owner, parent, json.dumps(prompt)),
        )
        data = {
            **body,
            "id": new_reply,
            "user_message": item,
            "messages": [{"role": "user", "content": prompt}],
        }
        meta = {
            **backend,
            "X-Company-WebUI-Message": new_reply,
            "X-Company-WebUI-User-Message": head,
        }
        return data, meta

    second, _ = next_turn("會議訂在週五下午", reply)
    follow_up = json.loads(
        request(18080, "/api/chat/completions", data=second, headers=who)
    )
    assert (
        ANSWER in follow_up["choices"][0]["message"]["content"] and len(recorded) == 2
    ), follow_up
    prior_id, prior_answer = db.execute(
        "SELECT w.id,j.result::jsonb->>'answer' FROM company_agent.web_jobs w JOIN company_agent.jobs j ON j.id=w.engine_job AND j.owner=w.owner WHERE w.chat=%s AND w.request_id=%s",
        (room, reply),
    ).fetchone()
    sources = {
        "uploads": [],
        "history_1": [],
        "previous_results": [
            {"job": prior_id, "answer": prior_answer, "web_sources": []}
        ],
    }
    assert recorded[1]["messages"][-1]["content"].endswith(
        json.dumps(sources, ensure_ascii=False)
    ), recorded[1]["messages"][-1]
    unsupported, unsupported_headers = next_turn("請產生 minutes.docx", reply)
    request(
        18082,
        "/v1/chat/completions",
        data=unsupported,
        headers=unsupported_headers,
        expected=422,
    )
    assert (
        db.execute(
            "SELECT count(*) FROM company_agent.web_jobs WHERE owner=%s", (owner,)
        ).fetchone()[0]
        == 2
    )
    # An incompatible older company job blocks this owner's FIFO, including after an upgrade.
    legacy_id = str(uuid4())
    db.execute(
        "INSERT INTO company_agent.web_jobs(id,owner,subject,chat,request_id,request_hash,status,payload,progress,created) VALUES(%s,%s,'native-subject',%s,%s,'legacy','queued',%s,'waiting',0)",
        (
            legacy_id,
            owner,
            room,
            uuid4().hex,
            json.dumps(
                {
                    "operation": "run",
                    "manifest": [{"path": "old.pdf"}],
                    "instruction": "legacy",
                }
            ),
        ),
    )
    overtaking, queued_meta = next_turn("另一個問題", reply)
    request(
        18082,
        "/v1/chat/completions",
        data=overtaking,
        headers=queued_meta,
        expected=409,
    )
    assert (
        db.execute(
            "SELECT status FROM company_agent.web_jobs WHERE id=%s", (legacy_id,)
        ).fetchone()[0]
        == "queued"
    )
    check_document_fifo(db, owner, who)
    cancelled = json.loads(request(
        18080, f"/agents/jobs/{legacy_id}/cancel",
        headers={**who, "Origin": "http://127.0.0.1:18080", "X-Company-Action": "1"}, data={},
    ))
    assert cancelled["status"] == "cancelled"
    request(
        18082,
        "/v1/chat/completions",
        data={"model": AGENT},
        headers={**backend, "X-Company-WebUI-User": "unknown"},
        expected=403,
    )
    # Hold the upstream model open while the ordinary browser Stop operation crosses the
    # stock host and the Rust listener. The worker must terminate before the model returns.
    model_started.clear()
    release_model.clear()
    active, _ = next_turn("取消測試，請等候", reply)
    pending, _ = next_turn("取消測試，這筆排在後面", reply)
    def state(turn):
        return db.execute(
            "SELECT status FROM company_agent.web_jobs WHERE owner=%s AND chat=%s AND request_id=%s",
            (owner, room, turn["id"]),
        ).fetchone()
    with ThreadPoolExecutor(max_workers=2) as pool:
        running = pool.submit(request, 18080, "/api/chat/completions", data=active, headers=who)
        try:
            assert model_started.wait(10)
            queued = pool.submit(request, 18080, "/api/chat/completions", data=pending, headers=who)
            deadline = time.monotonic() + 8
            while state(pending) != ("queued",) and time.monotonic() < deadline:
                time.sleep(.05)
            assert state(pending) == ("queued",)
            stop = f"/api/tasks/chat/{room}/stop"
            headers = {**who, "Origin": "http://127.0.0.1:18080"}
            request(18080, stop, headers=headers, data={})
            request(18080, stop, headers=headers, data={})
            deadline = time.monotonic() + 8
            while state(active) != ("cancelled",) and time.monotonic() < deadline:
                time.sleep(.05)
            assert state(active) == state(pending) == ("cancelled",)
            assert len(recorded) == 3
        finally:
            release_model.set()
        running.result(10)
        queued.result(10)
    # Stop a submission still preparing its EIP binding, before it has a queue row.
    import psycopg
    held, _ = next_turn("測試尚未入列的工作", reply)
    with psycopg.connect(db.info.dsn) as gate, ThreadPoolExecutor(max_workers=1) as pool:
        gate.execute("LOCK TABLE eip.accounts IN ACCESS EXCLUSIVE MODE")
        try:
            delayed = pool.submit(request, 18080, "/api/chat/completions", data=held, headers=who, expected=409)
            deadline = time.monotonic() + 8
            while not db.execute("SELECT EXISTS (SELECT FROM pg_stat_activity WHERE %s=ANY(pg_blocking_pids(pid)))", (gate.info.backend_pid,)).fetchone()[0]:
                assert time.monotonic() < deadline, "submission did not reach the admission gate"
                time.sleep(.05)
            request(18080, stop, headers=headers, data={})
        finally:
            gate.rollback()
        delayed.result(8)
        assert state(held) is None
    fresh, _ = next_turn("繼續詢問會議", reply)
    assert ANSWER in request(18080, "/api/chat/completions", data=fresh, headers=who).decode()
    print("Stock chat stop cancelled the active and queued company jobs; a new turn completed.", flush=True)
    db.execute(
        "DELETE FROM access_grant WHERE resource_type='model' AND resource_id=%s AND principal_id=%s",
        (AGENT, owner),
    )
    request(
        18082,
        "/v1/chat/completions",
        data={"model": AGENT},
        headers=backend,
        expected=403,
    )
    assert len(recorded) == 4
    return backend


def check_billing(who, backend, ordinary, spend):
    bill = {
        "model": "fixture-billed",
        "messages": [{"role": "user", "content": "hello"}],
        "stream": False,
    }
    billed = json.loads(request(18080, "/api/chat/completions", data=bill, headers=who))
    assert (
        billed["choices"][0]["message"]["content"] == "billed"
        and ordinary[0]["user"] == "personal-budget"
    ), billed
    request(
        18082,
        "/v1/chat/completions",
        data={**bill, "user": "someone-else"},
        headers=backend,
        expected=422,
    )
    request(
        18082,
        "/v1/chat/completions",
        data=bill,
        headers={**backend, "X-Company-WebUI-User": "unknown"},
        expected=403,
    )
    assert len(ordinary) == 1
    stream = request(
        18082,
        "/v1/chat/completions",
        data={
            **bill,
            "stream": True,
            "metadata": {"user_id": "other"},
            "logit_bias": {"13": -10},
            "logprobs": True,
            "top_logprobs": 2,
        },
        headers=backend,
    )
    assert (
        b"[DONE]" in stream
        and ordinary[-1]["logit_bias"] == {"13": -10}
        and ordinary[-1]["top_logprobs"] == 2
        and "metadata" not in ordinary[-1]
        and ordinary[-1]["user"] == "personal-budget"
    )
    request(
        18082,
        "/v1/chat/completions",
        headers=backend,
        data={**bill, "messages": [{"role": "user", "content": "busy"}]},
        expected=503,
        expect_headers={"Retry-After": "11", "Retry-After-Ms": "11000"},
    )
    daily = json.loads(
        request(
            18080,
            "/api/chat/completions",
            data={**bill, "model": "my_daily_usage"},
            headers=who,
        )
    )
    assert "額度" in daily["choices"][0]["message"]["content"] and spend == [
        ["native-subject"]
    ], daily


def check_unsatisfied_plan(db, owner, who, secret):
    import httpx

    with httpx.Client(base_url="http://127.0.0.1:18080", trust_env=False, timeout=30) as client:
        body = chat_turn(client, who, AGENT, "請整理現場工作紀錄。")
        response = client.post("/api/chat/completions", headers=who, json=body)
        assert response.is_success, (response.status_code, response.text[:350])
        duplicate = client.post("/api/chat/completions", headers=who, json=body)
        assert duplicate.status_code == 409 and "already exists" in duplicate.text
        replay = client.post(
            "http://127.0.0.1:18082/v1/chat/completions",
            headers={
                "Authorization": "Bearer " + secret,
                "X-Company-WebUI-User": owner,
                "X-Company-WebUI-Chat": body["chat_id"],
                "X-Company-WebUI-Task": "",
                "X-Company-WebUI-Message": body["id"],
                "X-Company-WebUI-User-Message": body["user_message"]["id"],
            },
            json={"model": AGENT, "messages": body["messages"]},
        )
        assert replay.is_success and replay.json()["choices"][0]["message"]["content"] == (
            response.json()["choices"][0]["message"]["content"]
        ), replay.text[:350]
        row, = db.execute(
            "SELECT w.status,j.result FROM company_agent.web_jobs w JOIN company_agent.jobs j "
            "ON j.id=w.engine_job AND j.owner=w.owner WHERE w.owner=%s AND w.chat=%s AND w.request_id=%s",
            (owner, body["chat_id"], body["id"]),
        ).fetchall()
        assert row[0] == "blocked", (row[0], response.text[:350])
        result = json.loads(row[1])
        assert result["model_steps"] == 1 and not result["resumable"]


def check_processes(group, config, secret, document_key):
    direct = Path(f"/proc/{group.pid}/task/{group.pid}/children").read_text().split()
    names = [(Path("/proc") / pid / "exe").resolve().name for pid in direct]
    assert len(names) == 11 and all((BIN / n).is_file() for n in names)
    assert all(
        (
            b"RUST_WEBUI_PROVIDER_KEY=" + secret.encode()
            in (Path("/proc") / pid / "environ").read_bytes().split(b"\0")
        )
        == (name == "visionnaire-chat")
        for pid, name in zip(direct, names)
    )
    for pid, name in zip(direct, names):
        assert "libpython" not in (Path("/proc") / pid / "maps").read_text()
        environ = (Path("/proc") / pid / "environ").read_bytes().split(b"\0")
        assert (
            b"OFFICIAL_DOCUMENT_LITELLM_API_KEY=" + document_key.encode() in environ
        ) == (name in {"eip-workbench", "company-agent-worker"})
    assert all(
        not (Path("/proc") / pid / "task" / pid / "children").read_text().strip()
        for pid in direct
    )
    for key in ("RUST_AGENT_PIPE_SOCKET", "RUST_EIP_HOST_SOCKET"):
        assert not Path(config[key]).exists()


def tool_reply(payload, tool, answer, call):
    return {
        "id": "native-only-model",
        "model": payload["model"],
        "choices": [
            {
                "index": 0,
                "finish_reason": "tool_calls",
                "message": {
                    "role": "assistant",
                    "content": None,
                    "tool_calls": [
                        {
                            "id": f"call_fixture_{call}",
                            "type": "function",
                            "function": {
                                "name": tool,
                                "arguments": json.dumps(
                                    answer, ensure_ascii=False
                                ),
                            },
                        }
                    ],
                },
            }
        ],
        "usage": {
            "prompt_tokens": 6,
            "completion_tokens": 3,
            "total_tokens": 9,
        },
    }


def exercise():
    import psycopg

    root = HERE.parents[2]
    assert not (root / "examples/openwebui/app.py").exists()
    assert not (root / "company_agent/api/service.py").exists()
    assert not (root / "company_mcp/serve.py").exists()
    assert not (HERE.parents[1] / "crates/eip-workbench/host/serve_host.py").exists()
    secret = uuid4().hex + uuid4().hex
    upstream_key = uuid4().hex
    recorded = []
    model_started, release_model = Event(), Event()
    ordinary = []
    usage_key = uuid4().hex
    document_key = uuid4().hex
    spend = []
    external_worker = external_mode()
    bound = BoundAgent() if "--bound-agent" in sys.argv else None

    class Model(BaseHTTPRequestHandler):
        def send_bytes(self, data, mime="application/json"):
            self.send_response(200)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            uri = urlsplit(self.path)
            assert (
                uri.path == "/spend/logs/v2"
                and self.headers["Authorization"] == "Bearer " + usage_key
            )
            spend.append(parse_qs(uri.query)["end_user"])
            self.send_bytes(json.dumps({"total_pages": 1, "data": []}).encode())

        def do_POST(self):
            assert (
                self.path == "/v1/chat/completions"
                and self.headers["Authorization"] == "Bearer " + upstream_key
            )
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if payload["model"] == "fixture-billed":
                ordinary.append(payload)
                if payload["messages"][0]["content"] == "busy":
                    self.send_response(503)
                    self.send_header("Retry-After", "11")
                    self.send_header("Retry-After-Ms", "11000")
                    self.end_headers()
                    return
                if payload.get("stream"):
                    self.send_bytes(
                        b'data: {"choices":[{"index":0,"delta":{"content":"billed"}}]}\n\ndata: [DONE]\n\n',
                        "text/event-stream",
                    )
                else:
                    self.send_bytes(
                        json.dumps(
                            {
                                "id": "chatcmpl-fixture",
                                "object": "chat.completion",
                                "model": payload["model"],
                                "choices": [
                                    {
                                        "index": 0,
                                        "finish_reason": "stop",
                                        "message": {
                                            "role": "assistant",
                                            "content": "billed",
                                        },
                                    }
                                ],
                            }
                        ).encode()
                    )
                return
            recorded.append(payload)
            if not bound and not external_worker and (len(recorded) == 1 or "取消測試，請等候" in json.dumps(payload, ensure_ascii=False)):
                model_started.set()
                assert release_model.wait(25), "browser did not finish the progress check"
            tool = "complete_job"
            answer = {
                "summary": ANSWER,
                "outcome": "needs_input",
                "artifact_ids": [],
                "missing_inputs": ["日期"],
            }
            if bound:
                if bound.source == "paid_document" and not payload.get("tools"):
                    import native_agent_documents
                    self.send_bytes(json.dumps(native_agent_documents.model_reply(bound, payload)).encode())
                    return
                tool, answer = bound.model_step(payload)
            response = tool_reply(payload, tool, answer, len(recorded))
            data = json.dumps(response).encode()
            self.send_bytes(data)

    forwarded = {
        "X-Company-WebUI-User": "{{USER_ID}}",
        "X-Company-WebUI-Chat": "{{CHAT_ID}}",
        "X-Company-WebUI-Message": "{{MESSAGE_ID}}",
        "X-Company-WebUI-User-Message": "{{USER_MESSAGE_ID}}",
        "X-Company-WebUI-Task": "{{TASK}}",
    }
    config = {
        **os.environ,
        "RUST_WEBUI_HOST_PORT": "28080",
        "WEBUI_PORT": "18080",
        "WEBUI_URL": "http://127.0.0.1:18080",
        "RUST_WEBUI_PROVIDER_KEY": secret,
        "OFFICIAL_DOCUMENT_LITELLM_API_KEY": document_key,
        "RUST_WEBUI_BILLED_MODELS": "fixture-billed",
        "RUST_WEBUI_BILLING_PROVIDER": "corporate",
        "LITELLM_USAGE_BASE_URL": "http://127.0.0.1:19017",
        "LITELLM_USAGE_READER_KEY": usage_key,
        "OPENAI_API_KEYS": upstream_key,
        "OPENAI_API_BASE_URLS": "http://127.0.0.1:19017/v1",
        "COMPANY_AGENT_GRAPH_PYTHON": "/unavailable/python",
        "RUST_WEBUI_PYTHON": "/unavailable/python",
        "COMPANY_AGENT_VISIONNAIRE_PORT": "28082",
    }
    stock = {
        k: v
        for k, v in os.environ.items()
        if k not in {"PYTHONPATH", "RUST_EIP_HOST_SOCKET", "RUST_AGENT_PIPE_SOCKET"}
    }
    stock.update(
        OPENAI_API_KEYS=secret,
        OPENAI_API_BASE_URLS="http://127.0.0.1:18082/v1",
        OPENAI_API_CONFIGS=json.dumps(
            {
                "0": {
                    "headers": forwarded,
                    "model_ids": [AGENT, DOCUMENT, "my_daily_usage", "fixture-billed"],
                }
            }
        ),
        ENABLE_FUNCTIONS="false",
        ENABLE_PLUGINS="false",
        ENABLE_OLLAMA_API="false",
        ENABLE_PERSISTENT_CONFIG="false",
        ENABLE_SIGNUP="true",
        WEBUI_URL=config["WEBUI_URL"],
    )
    with ExitStack() as stack:
        if bound:
            bound.start(stack, config)
        document_calls = start_document_model(stack, document_key)
        model = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 19017), Model))
        Thread(target=model.serve_forever, daemon=True).start()
        stack.callback(model.shutdown)
        external = stack.enter_context(
            process(
                [
                    sys.executable,
                    "-I",
                    "-m",
                    "uvicorn",
                    "open_webui.main:app",
                    "--host",
                    "127.0.0.1",
                    "--port",
                    "28080",
                ],
                env=stock,
                cwd=Path(stock["DATA_DIR"]).parent,
            )
        )
        wait_for(external, 28080, "/health")
        valves = Path(config["DATA_DIR"]) / "mcp-document-valves.json"
        valves.write_text("{}")
        valves.chmod(0o600)
        config.update(
            COMPANY_MCP_EIP_TRANSPORT_ACKNOWLEDGED="true",
            RUST_EIP_DOCUMENT_VALVES_FILE=str(valves),
        )
        sections = stack.enter_context(service_sections(config))
        toml = stack.enter_context(NamedTemporaryFile(mode="w", suffix=".toml"))
        for section, values in sections.items():
            toml.write(f"[{section}]\n")
            for key, value in values.items():
                if key[0].isupper() and not key.startswith("BWRAP_"):
                    toml.write(f"{key}={json.dumps(value)}\n")
        toml.flush()
        group = stack.enter_context(
            process(
                [
                    BIN / "ai-gateway",
                    "--config",
                    toml.name,
                    "native",
                    "run",
                    "--rust-only",
                    "--company-ai-bridge",
                    "listener",
                    "chat",
                    *([] if external_worker else ["worker"]),
                    "gateway",
                    "identity",
                    "agent",
                    "management",
                    "usage",
                    "mcp",
                    "mcp-authority",
                    "eip",
                ],
                env=config,
            )
        )
        wait_for(group, 18080, "/health")
        assert (
            json.loads(
                wait_for(
                    group, 18082, "/v1/models", headers={"Authorization": "Bearer " + secret}
                )
            )["data"][0]["id"]
            == AGENT
        )
        request(18082, "/v1/models", expected=401)
        if not external_worker:
            wait_for(group, 18090, "/readyz")
        administrator = json.loads(
            request(
                18080,
                "/api/v1/auths/signup",
                data={
                    "name": "Operator",
                    "email": "operator@example.invalid",
                    "password": "test-" + uuid4().hex,
                },
            )
        )
        admin_headers = {"Authorization": "Bearer " + administrator["token"]}
        credentials = {
            "email": "native@example.invalid",
            "password": "test-" + uuid4().hex,
        }
        # Provision a local fixture on the isolated stock host. The public identity
        # management route uses the external Keycloak administrator flow.
        request(
            28080,
            "/api/v1/auths/add",
            headers=admin_headers,
            data={**credentials, "name": "Fixture", "role": "user"},
        )
        login = json.loads(request(18080, "/api/v1/auths/signin", data=credentials))
        owner, token = login["id"], login["token"]
        who = {"Authorization": "Bearer " + token}
        db = stack.enter_context(
            psycopg.connect(config["DATABASE_URL"], autocommit=True)
        )
        db.execute(
            "UPDATE \"user\" SET oauth=%s,role='user' WHERE id=%s",
            (
                json.dumps(
                    {
                        "oidc": {"sub": "native-subject"},
                        "corporate": {"sub": "personal-budget"},
                    }
                ),
                owner,
            ),
        )
        for mid in (AGENT, DOCUMENT, "my_daily_usage", "fixture-billed"):
            resource = json.loads(
                request(
                    18080,
                    "/api/v1/models/create",
                    headers=admin_headers,
                    data={
                        "id": mid,
                        "name": mid,
                        "base_model_id": None,
                        "meta": {},
                        "params": {},
                        "access_grants": [
                            {
                                "principal_type": "user",
                                "principal_id": owner,
                                "permission": "read",
                            }
                        ],
                    },
                )
            )
            assert resource["user_id"] == administrator["id"] and resource["is_active"]
        assert not json.loads(request(18080, "/api/v1/eip/status", headers=who))[
            "linked"
        ]
        request(18080, "/api/v1/eip/health", headers=who, expected=403)
        assert not db.execute("SELECT EXISTS(SELECT FROM function)").fetchone()[0]
        if external_worker in SCENARIOS:
            SCENARIOS[external_worker]().exercise(db, owner, who, admin_headers, config)
            return
        if "--upload-agent" in sys.argv:
            BoundAgent().check_upload(db, owner, who, admin_headers, config)
            check_unsatisfied_plan(db, owner, who, secret)
            print("Stock WebUI verified current and historical DOCX, scoped DXF text, owner-billed image analysis and terminal unsupported work.", flush=True)
            return
        if bound:
            bound.exercise(db, owner, who, admin_headers, config)
            check_processes(group, config, secret, document_key)
            return
        check_paid_confirmation(db, owner, token, who, config)
        backend = check_agent_turns(db, owner, who, secret, recorded, model_started, release_model)
        document_jobs(db, owner, who, admin_headers, secret, document_calls, valves)
        check_billing(who, backend, ordinary, spend)
        db.execute("UPDATE model SET user_id=%s WHERE id='fixture-billed'", (owner,))
        request(
            18082,
            "/v1/chat/completions",
            headers=backend,
            data={
                "model": "fixture-billed",
                "messages": [{"role": "user", "content": "test"}],
            },
            expected=503,
        )
        assert len(ordinary) == 3
        db.execute(
            'UPDATE "user" SET oauth=%s WHERE id=%s',
            (json.dumps({"corporate": {"sub": "administrator-budget"}}), administrator["id"]),
        )
        admin_provider = {**backend, "X-Company-WebUI-User": administrator["id"]}
        bill = {"model": "fixture-billed", "messages": [{"role": "user", "content": "test"}]}
        # Existing workspace overrides also control administrators using the private provider.
        request(18082, "/v1/chat/completions", headers=admin_provider, data=bill, expected=503)
        db.execute(
            "UPDATE model SET user_id=%s,is_active=false WHERE id='fixture-billed'",
            (administrator["id"],),
        )
        request(18082, "/v1/chat/completions", headers=admin_provider, data=bill, expected=503)
        db.execute("DELETE FROM model WHERE id='fixture-billed'")
        request(18082, "/v1/chat/completions", headers=backend, data=bill, expected=503)
        request(18080, "/api/chat/completions", headers=admin_headers, data=bill)
        assert len(ordinary) == 4 and ordinary[-1]["user"] == "administrator-budget"
        check_processes(group, config, secret, document_key)
        print(
            "Stock WebUI: two public chat turns, owned prior answer, SSE replay, unsupported work rejected before billing, EIP status and 11 native service processes passed.",
            flush=True,
        )


if __name__ == "__main__":
    if "--child" in sys.argv:
        exercise()
    else:
        profile = DEBUG_BIN.with_name("release") if "--release" in sys.argv else DEBUG_BIN
        # Operators can run the same public contracts against one immutable deployable release.
        binaries = Path(os.environ.get("GATEWAY_TEST_BIN_DIR", profile)).resolve(strict=True)
        if "--no-compat" in sys.argv:
            worker = (binaries / "company-agent-worker").read_bytes()
            dispatcher = HERE.parents[1] / "crates/company-agent/src/bin/dispatcher"
            for script in (
                "graph_executor.py",
                "model_transport.py",
                "role_handoff.py",
            ):
                signature = (dispatcher / script).read_bytes()[:128]
                assert signature not in worker, f"worker embeds {script}"
            eip = (binaries / "eip-workbench").read_bytes()
            document_pipe = "official_document_processor_pipe.py"
            for folder in (
                HERE.parents[2] / "examples/openwebui/functions",
                HERE.parents[1] / "crates/eip-workbench/host",
            ):
                assert (folder / document_pipe).read_bytes()[:256] not in eip
        in_namespace(
            HERE, hide_sources=True, binaries=binaries,
            bound_agent="--bound-agent" in sys.argv, source_mode=external_mode(),
        )
