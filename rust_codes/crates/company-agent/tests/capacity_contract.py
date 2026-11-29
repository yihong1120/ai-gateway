"""Administrator-only live capacity sources and persistent queue depth on both worker modes."""

import contextlib
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from nas_contract import JsonHandler, postgres, serve


class Metrics(JsonHandler):
    errors = set()
    calls = []

    def do_GET(self):
        token = self.headers.get("Cookie", "").removeprefix("session=")
        self.calls.append((self.path, token))
        if self.path == "/api/v1/auths/":
            value = {"id": token, "role": "admin" if token == "admin" else "user"}
            return self.reply(value, 200 if token in ("alice", "admin") else 401)
        if self.path in self.errors:
            return self.reply({"detail": "fixture unavailable"}, 503)
        runtime = {
            "eip": {
                "limit": 7,
                "active": 2,
                "waiting": 0,
                "manual_tasks": 1,
                "automatic_accounts": 2,
            },
            "models": {"limit": 8, "active": 2},
            "ocr": {"limit": 6, "active": 1},
            "documents": {"limit": 5, "active": 1, "resource_waiting": 4},
            "native_manual": {"limit": 4, "active": 3, "waiting": 2},
        }
        if self.path == "/capacity":
            assert (
                not token
                and "Authorization" not in self.headers
                and "X-User-Id" not in self.headers
            )
            return self.reply(
                {
                    "company_agent": {"limit": 2, "active": 1},
                    "documents": {"limit": 1, "executing": 1},
                    "models": {"limit": 4, "active": 1},
                    "compatibility": {
                        "ocr": {"limit": 1, "active": 1},
                        "models": {"limit": 3, "active": 0},
                        "documents": {"limit": 2, "active": 1, "waiting": 3},
                    },
                    "owner": "secret-customer",
                    "claimed_job_id": "sensitive-value",
                }
            )
        assert token == "admin" and "X-User-Id" not in self.headers
        if self.path == "/internal/runtime-capacity":
            return self.reply(runtime)
        assert self.path == "/agents/capacity"
        runtime["company_agent"] = {
            "limit": 9,
            "active": 3,
            "max_pending": 120,
            "max_pending_per_user": 11,
            "mutation_locks": {
                "global": {
                    "acquisitions": 7,
                    "failures": 1,
                    "seconds": 4.1,
                    "max_seconds": 3.1,
                },
                "other-user": {"secret": 1},
            },
        }
        runtime["documents"].update(waiting=99, executing=3)
        return self.reply(runtime)


def run(binary):
    with tempfile.TemporaryDirectory() as temp, contextlib.ExitStack() as stack:
        root = Path(temp)
        base = stack.enter_context(serve(Metrics))
        dsn, db = stack.enter_context(postgres(root))
        for i, (kind, status, owner, created) in enumerate(
            [
                ("company", "queued", "alice", 10),
                ("company", "running", "alice", 12),
                ("document", "queued", "alice", 2),
                ("document", "queued", "admin", 1),
                ("company", "running", "admin", 3),
            ]
        ):
            db.execute(
                "INSERT INTO web_jobs(id,owner,subject,chat,request_id,request_hash,payload,status,progress,created,kind) VALUES(%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)",
                (
                    f"private-{i}",
                    owner,
                    "private-sub",
                    "ignored",
                    str(i),
                    "sample",
                    "{}",
                    status,
                    "",
                    created,
                    kind,
                ),
            )
        for mode in ("host", "native"):
            with socket.socket() as sock:
                sock.bind(("127.0.0.1", 0))
                port = sock.getsockname()[1]
            env = {
                "PATH": os.environ["PATH"],
                "HOME": temp,
                "COMPANY_AGENT_DATABASE_URL": dsn,
                "EIP_WEBUI_ORIGIN": "https://example.test",
                "COMPANY_AGENT_WEBUI_URL": base,
                "COMPANY_AGENT_HTTP_LISTEN": f"127.0.0.1:{port}",
            }
            if mode == "native":
                env.update(
                    RUST_AGENT_WORKER_METRICS_BASE=base,
                    RUST_AGENT_EIP_METRICS_BASE=base,
                )
            proc = subprocess.Popen([binary], env=env)
            try:
                for _ in range(100):
                    if proc.poll() is not None:
                        raise RuntimeError("HTTP server exited")
                    try:
                        with socket.create_connection(("127.0.0.1", port), 0.1):
                            break
                    except OSError:
                        time.sleep(0.05)

                def get(user, code=200):
                    req = urllib.request.Request(
                        f"http://127.0.0.1:{port}/agents/capacity",
                        headers={"Cookie": "session=" + user, "X-User-Id": "admin"},
                    )
                    try:
                        res = urllib.request.urlopen(req, timeout=5)
                    except urllib.error.HTTPError as err:
                        res = err
                    with res:
                        raw = res.read()
                        assert res.status == code, (res.status, raw)
                        assert not any(
                            s in raw
                            for s in (
                                b"private-",
                                b"secret-customer",
                                b"sensitive-value",
                                b"other-user",
                            )
                        )
                        assert res.headers["cache-control"] == "no-store"
                        return json.loads(raw)

                Metrics.calls.clear()
                get("missing", 401)
                get("alice", 403)
                assert all(path == "/api/v1/auths/" for path, _ in Metrics.calls)
                data = get("admin")
                assert (
                    data["company_agent"]["waiting"] == 1
                    and data["documents"]["waiting"] == 2
                )
                assert data["ocr"]["active"] == 1 and data["models"]["active"] == 2
                job = urllib.request.Request(
                    f"http://127.0.0.1:{port}/agents/jobs/private-0",
                    headers={"Cookie": "session=alice"},
                )
                with urllib.request.urlopen(job, timeout=5) as response:
                    assert (
                        json.load(response)["progress"]
                        == "已排入佇列，你有 1 筆工作執行中、1 筆較早送出的工作也在等待"
                    )
                if mode == "native":
                    assert (
                        data["company_agent"]["active"] == 1
                        and data["documents"]["executing"] == 1
                    )
                    assert (
                        data["eip"]["manual_tasks"] == 6
                        and data["eip"]["native_manual"]["waiting"] == 2
                    )
                    assert data["worker"]["compatibility"]["ocr"] == {
                        "active": 1,
                        "limit": 1,
                    }
                    assert data["worker"]["models"]["active"] == 1
                    assert not any(
                        path == "/agents/capacity" for path, _ in Metrics.calls
                    )
                    Metrics.errors.add("/capacity")
                    get("admin", 503)
                    Metrics.errors.clear()
                    Metrics.errors.add("/internal/runtime-capacity")
                    get("admin", 503)
                    Metrics.errors.clear()
                else:
                    assert (
                        data["company_agent"]["active"] == 3
                        and data["documents"]["executing"] == 3
                    )
                    assert (
                        data["company_agent"]["mutation_locks"]["global"][
                            "acquisitions"
                        ]
                        == 7
                    )
                    assert "worker" not in data and data["eip"]["manual_tasks"] == 1
            finally:
                proc.terminate()
                proc.wait(8)
        print(
            "Admin capacity contracts passed for host and native modes: owner-scoped queued and running counts, queue SQL, worker slots, live EIP/OCR/model metrics, provenance, failure and information filtering"
        )


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve(strict=True))
