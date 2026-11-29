"""Private TLS Tavily fixture, actual worker permissions and scoped WebUI research."""

import json
import socket
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from uuid import uuid4

from native_document_jobs import chat_turn

DOMAIN = "public-web-fixture.example.org"
URL = "https://" + DOMAIN + "/2026-survey"
FINDING = "Survey results published in district 74"
QUERY = "District road survey report"


def start(stack, tls):
    assert socket.gethostbyname("api.tavily.com") == "127.0.0.1"
    assert socket.gethostbyname(DOMAIN) == "93.184.216.34"
    key, requests = uuid4().hex, []

    class Tavily(BaseHTTPRequestHandler):
        def do_POST(self):
            assert (
                self.path == "/search"
                and self.headers["Authorization"] == "Bearer " + key
            )
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert request["query"] == QUERY and request["max_results"] == 2
            assert request["include_usage"] and not request["include_answer"]
            requests.append(request)
            result = {
                "usage": {"credits": 1},
                "results": [
                    {"url": URL, "title": "Road survey", "content": FINDING},
                    {
                        "url": "http://127.0.0.1/private",
                        "title": "Private",
                        "content": "must not appear",
                    },
                ],
            }
            raw = json.dumps(result).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

    server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 443), Tavily))
    server.socket = tls.wrap_socket(server.socket, server_side=True)
    Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    return key, requests


def model_step(mode, payload, step):
    if step == 0:
        return "delegate_research", {"task": "搜尋公開道路調查報告。"}
    if step == 1:
        return "search_web", {"query": QUERY, "count": 2}
    allowed = mode.source == "search"
    if step == 2:
        found = json.loads(payload["messages"][-1]["content"])
        if allowed:
            assert (
                found["status"] == "ok"
                and found["skipped_results"] == 1
                and found["credits"] == 1
            ), found
            assert [r["content"] for r in found["results"]] == [FINDING]
            assert [s["url"] for s in found["web_sources"]] == [URL]
        else:
            assert found["status"] == "error" and FINDING not in json.dumps(
                payload["messages"]
            ), found
    assert step in (2, 3)
    name = "complete_assignment" if step == 2 else "complete_job"
    return name, {
        "outcome": "completed" if allowed else "blocked",
        "summary": FINDING if allowed else "此帳戶無法搜尋。",
        "artifact_ids": [],
    }


def check(mode, db, client, owner, who):
    secret, requests = mode.tavily

    def config(key, value):
        db.execute(
            "INSERT INTO config(key,value) VALUES(%s,%s::json) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            (key, json.dumps(value)),
        )

    config("web.search.enable", True)
    config("web.search.engine", "tavily")
    config("web.search.tavily_api_key", secret)
    config("web.search.domain.filter_list", [DOMAIN])
    config("web.search.result_count", 2)
    for allowed in (True, False):
        config("user.permissions", {"features": {"web_search": allowed}})
        mode.steps.clear()
        mode.source = "search" if allowed else "search_denied"
        turn = chat_turn(
            client, who, "company_work_assistant", "請搜尋公開道路調查報告。"
        )
        reply = client.post("/api/chat/completions", headers=who, json=turn)
        assert reply.is_success, (reply.status_code, reply.text[:400], mode.steps)
        assert (FINDING in reply.text) == allowed and len(requests) == 1, (
            reply.text[:400],
            requests,
        )
        result = db.execute(
            "SELECT w.status,j.result FROM company_agent.web_jobs w JOIN company_agent.jobs j ON j.id=w.engine_job AND j.owner=w.owner "
            "WHERE w.chat=%s AND w.owner=%s",
            (turn["chat_id"], owner),
        ).fetchone()
        assert result[0] == ("done" if allowed else "blocked"), result[0]
        sources = json.loads(result[1])["web_sources"]
        assert [s["url"] for s in sources] == ([URL] if allowed else []), sources
