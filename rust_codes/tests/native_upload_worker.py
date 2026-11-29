"""Run the real worker's first-level Office sandbox while stock WebUI serves its isolated browser."""

from contextlib import ExitStack, nullcontext
import json
import subprocess
from tempfile import NamedTemporaryFile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread
from uuid import uuid4

from native_bound_jobs import BoundAgent
from native_only_stack import SCENARIOS, tool_reply
from native_vision_jobs import model_reply


def verify(binaries, environment, browser, *, scenario="--upload-agent"):
    # The worker and private browser share only this test's PostgreSQL socket and upload directory.
    # Model calls use the loopback fixture. Scenarios can also start private source fixtures.
    specialised = SCENARIOS.get(scenario)
    mode = specialised() if specialised else BoundAgent()
    key = uuid4().hex

    class Model(BaseHTTPRequestHandler):
        def do_POST(self):
            assert self.path == "/v1/chat/completions" and self.headers["Authorization"] == "Bearer " + key
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            self.reply(self.next_reply(payload))

        def next_reply(self, payload):
            if specialised:
                tool, args = mode.model_step(payload)
                return tool_reply(payload, tool, args, mode.attempts)
            phases = {0: "uploads", 4: "history_1", 8: "cad", 13: "vision"}
            if mode.attempts in phases:
                mode.steps.clear()
                mode.source = phases[mode.attempts]
            if mode.attempts == 15:
                response = model_reply(payload)
                mode.attempts += 1
            elif mode.attempts == 19:
                assert payload["user"] == "native-subject"
                assert all(t["function"]["name"] != "unavailable_provider_operation" for t in payload["tools"])
                # The provider can still emit a tool call it was never offered.
                tool = "unavailable_provider_operation"
                answer = {}
                mode.attempts += 1
                response = tool_reply(payload, tool, answer, mode.attempts)
            else:
                assert mode.attempts < 19, "terminal work attempted another paid model request"
                tool, answer = mode.model_step(payload)
                response = tool_reply(payload, tool, answer, mode.attempts)
            return response

        def reply(self, response):
            data = json.dumps(response).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
        Thread(target=model.serve_forever, daemon=True).start()
        worker_env = {
            k: environment[k]
            for k in (
                "PATH",
                "DATA_DIR",
                "DATABASE_URL",
                "COMPANY_AGENT_DATABASE_URL",
                "COMPANY_AGENT_CONFIG",
            )
        }
        worker_env.update(
            OPENAI_API_KEYS=key,
            OPENAI_API_BASE_URLS=f"http://127.0.0.1:{model.server_port}/v1",
        )
        try:
            fixture = mode.worker_fixture(worker_env, environment) if hasattr(mode, "worker_fixture") else nullcontext()
            with ExitStack() as children:
                children.enter_context(fixture)
                early_browser = None
                if hasattr(mode, "wait_for_configuration"):
                    early_browser = children.enter_context(subprocess.Popen(browser, env=environment))
                    children.callback(early_browser.terminate)
                    mode.wait_for_configuration(environment, early_browser)
                command = [binaries / "company-agent-worker", "--native-only"]
                if scenario == "--federation-agent":
                    # Exercise the normal secret projection from the site's private TOML.
                    config = children.enter_context(NamedTemporaryFile(mode="w", suffix=".toml"))
                    config.write("[webui]\n")
                    for name, value in worker_env.items():
                        if name not in ("PATH", "SSL_CERT_FILE"):
                            config.write(f"{name} = {json.dumps(value)}\n")
                    config.flush()
                    command = [binaries / "ai-gateway", "--config", config.name,
                               "native", "--bin-dir", binaries, "run", "--rust-only", "worker"]
                    worker_env = {key: worker_env[key] for key in ("PATH", "SSL_CERT_FILE")}
                worker = children.enter_context(
                    subprocess.Popen(
                        command,
                        env=worker_env,
                        cwd=Path(environment["DATA_DIR"]).parent,
                    )
                )
                try:
                    if early_browser:
                        assert early_browser.wait(timeout=180) == 0
                    else:
                        subprocess.run(browser, env=environment, check=True, timeout=180)
                    assert worker.poll() is None and mode.attempts == (
                        specialised.expected_steps if specialised else 20
                    )
                finally:
                    worker.terminate()
                    worker.wait(timeout=30)
        finally:
            model.shutdown()
