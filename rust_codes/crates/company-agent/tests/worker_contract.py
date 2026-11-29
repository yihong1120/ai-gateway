"""Exercise the normal v31 executor and Rust dispatcher. All service URLs point to this fixture."""

import asyncio
import hashlib
import json
import math
import mmap
import os
import random
import socket
import statistics
import sys
import time
import uuid
from pathlib import Path

import aiohttp.web
import psycopg
from cryptography.fernet import Fernet

from company_agent.evals.sandbox import make_state_directory


def check_embedded_executor(compiled_native):
    dispatcher = Path(__file__).resolve().parents[1] / "src" / "bin" / "dispatcher"
    with (
        open(sys.argv[1], "rb") as stream,
        mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as image,
    ):
        for name in ("graph_executor.py", "model_transport.py", "role_handoff.py"):
            source = (dispatcher / name).read_bytes()
            assert (image.find(source) >= 0) == (not compiled_native), name
            assert (image.find(source.splitlines()[0]) >= 0) == (not compiled_native), (
                name
            )


async def main():
    compiled_native = sys.argv[2:] == ["--compiled-native"]
    check_embedded_executor(compiled_native)
    directory = Path(os.environ["DATA_DIR"])
    directory.mkdir(mode=0o700)
    state = directory / "company_agent"
    make_state_directory(state)
    key = Path(os.environ["EIP_AUTOMATION_KEY_FILE"])
    key.write_bytes(Fernet.generate_key())
    key.chmod(0o600)
    config = Path(os.environ["COMPANY_AGENT_CONFIG"])
    config.write_text(
        json.dumps(
            {
                "state_dir": str(state),
                "orchestration_mode": "chat",
                "max_concurrent_jobs": 2,
                "summary_trigger_tokens": 2048,
            }
        )
    )
    # Initialize the host's actual identity store without creating a login session.
    import importlib

    importlib.import_module(
        "open_webui.config"
    )  # Initializes the disposable host schema.
    from open_webui.models.users import Users

    from company_agent.api.service import create_service
    from examples.official_document_workflow.runtime import (
        WorkflowResources,
        WorkflowSettings,
    )

    owner = str(uuid.uuid4())
    subject = "oidc-fixture-subject"
    user = await Users.insert_new_user(
        owner,
        "Fixture",
        "fixture@example.invalid",
        role="user",
        oauth={"oidc": {"sub": subject}},
    )
    assert user and user.role == "user"

    collision = str(uuid.uuid4())
    other_user = await Users.insert_new_user(
        collision,
        "Other",
        "other-fixture@example.invalid",
        role="pending",
        oauth={"oidc": {"sub": "other-fixture"}},
    )
    assert other_user

    def duplicate_link(enabled):
        from psycopg.types.json import Jsonb

        with psycopg.connect(os.environ["DATABASE_URL"]) as db:
            db.execute(
                'UPDATE public."user" SET oauth=%s WHERE id=%s',
                (
                    Jsonb({"oidc": {"sub": subject if enabled else "other-fixture"}}),
                    collision,
                ),
            )

    calls = []
    fail_after_summary = False
    gemini_interrupt = False
    first_fail = True
    delay_ms = 0
    delegated = []
    batch_upstream = []
    hold_task = None
    call_started = asyncio.Event()
    relay_disconnected = asyncio.Event()

    async def model(request):
        nonlocal first_fail, fail_after_summary, gemini_interrupt
        assert request.headers["Authorization"] == "Bearer synthetic-worker"
        data = await request.json()
        assert (
            data["user"] == subject
            and data["metadata"]["spend_logs_metadata"]["ai_usage_source"]
            == "company_agent"
        )
        assert not data["fallbacks"] and data["num_retries"] == 0
        if data.get("tools"):
            assert data["tool_choice"] == "required"
        calls.append(data)
        if batch_upstream:
            return await batch_upstream[0](request, data)
        if "等待 Rust 委派傳輸" in str(data["messages"]):
            connection = request.transport
            call_started.set()
            for _ in range(500):
                if connection.is_closing():
                    relay_disconnected.set()
                    break
                await asyncio.sleep(0.02)
            return aiohttp.web.json_response(
                {"error": {"message": "ended"}}, status=503
            )
        if "委派收到單次 429" in str(data["messages"]):
            return aiohttp.web.json_response(
                {"error": {"message": "fixture quota unavailable"}},
                status=429,
                headers={"Retry-After": "0"},
            )
        if (
            gemini_interrupt
            and data["model"] == "gemini-fixture"
            and any(m["role"] == "tool" for m in data["messages"])
        ):
            gemini_interrupt = False
            return aiohttp.web.json_response(
                {"error": {"message": "fixture after durable signed tool receipt"}},
                status=503,
            )
        if hold_task and hold_task in str(data["messages"]):
            call_started.set()
            await asyncio.sleep(3)
            return aiohttp.web.json_response(
                {"error": {"message": "fixture request ended"}}, status=503
            )
        if delay_ms:
            await asyncio.sleep(delay_ms / 1000)
        if (
            fail_after_summary
            and data.get("tools")
            and "摘要後恢復" in str(data["messages"])
        ):
            fail_after_summary = False
            return aiohttp.web.json_response(
                {"error": {"message": "after durable summary"}}, status=503
            )
        if first_fail:
            first_fail = False
            return aiohttp.web.json_response(
                {"error": {"message": "fixture"}}, status=503
            )
        if not data.get("tools"):
            assert (
                "摘要聊天背景" in str(data["messages"])
                and data["max_completion_tokens"] == 2048
            )
            return aiohttp.web.json_response(
                {
                    "id": "chatcmpl-summary",
                    "object": "chat.completion",
                    "created": 1,
                    "model": data["model"],
                    "choices": [
                        {
                            "index": 0,
                            "finish_reason": "stop",
                            "message": {
                                "role": "assistant",
                                "content": "前文為測試會議。",
                            },
                        }
                    ],
                    "usage": {
                        "prompt_tokens": 60,
                        "completion_tokens": 6,
                        "total_tokens": 66,
                    },
                }
            )
        args = {
            "outcome": "needs_input",
            "missing_inputs": ["日期"],
            "summary": "請提供會議日期。",
            "artifact_ids": [],
        }
        if any(
            "驗證工具修正" in str(m.get("content")) for m in data["messages"]
        ) and not any(m["role"] == "tool" for m in data["messages"]):
            args["artifact_ids"] = ["not-created-by-this-job"]
        tool = "complete_job"
        if delegated:
            tool, args = delegated.pop(0)
            if callable(args):
                args = args()
            advertised = [x["function"]["name"] for x in data.get("tools", [])]
            assert tool in advertised, (tool, advertised)
        return aiohttp.web.json_response(
            {
                **(
                    {"fixture_padding": "A" * 3_100_000}
                    if tool.startswith("delegate_")
                    and "大型模型回應移交" in str(data["messages"])
                    else {}
                ),
                "id": "chatcmpl-fixture",
                "object": "chat.completion",
                "created": 1,
                "model": data["model"],
                "choices": [
                    {
                        "index": 0,
                        "finish_reason": "tool_calls",
                        "message": {
                            "role": "assistant",
                            "content": None,
                            "tool_calls": [
                                {
                                    "id": "p__thought__" + "A" * 220
                                    if data["model"]
                                    .split("/")[-1]
                                    .lower()
                                    .startswith("gemini-")
                                    else "call_fixture",
                                    "type": "function",
                                    "function": {
                                        "name": tool,
                                        "arguments": json.dumps(
                                            args, ensure_ascii=False
                                        ),
                                    },
                                }
                            ],
                        },
                    }
                ],
                "usage": {
                    "prompt_tokens": 10,
                    "completion_tokens": 5,
                    "total_tokens": 15,
                },
            }
        )

    app = aiohttp.web.Application()
    app.router.add_post("/v1/chat/completions", model)
    server = aiohttp.web.AppRunner(app)
    await server.setup()
    site = aiohttp.web.TCPSite(server, "127.0.0.1", 0)
    await site.start()
    os.environ["OPENAI_API_BASE_URLS"] = f"http://127.0.0.1:{server.addresses[0][1]}/v1"
    try:
        service = create_service()
        workflow = WorkflowResources(WorkflowSettings.from_environment())

        def submit(person, billing, instruction):
            return service.queue.submit(
                person, billing, str(uuid.uuid4()), str(uuid.uuid4()), instruction, []
            )

        async def worker(*mode):
            proc = await asyncio.create_subprocess_exec(
                sys.argv[1],
                "--drain",
                *mode,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
            )
            stdout, stderr = await asyncio.wait_for(proc.communicate(), 100)
            return proc.returncode, stdout, stderr

        if compiled_native:
            first_fail = False
            trap = directory.parent / "forbidden-graph-interpreter"
            trap.write_text('#!/bin/sh\n: > "$0.started"\nexit 97\n')
            trap.chmod(0o700)
            os.environ["COMPANY_AGENT_GRAPH_PYTHON"] = str(trap)
            for flags in ((), ("--native-only",)):
                with workflow.bind():
                    job = submit(owner, subject, "以純 Rust 確認會議日期")
                rc, _, err = await worker(*flags)
                assert rc == 0, err.decode()[-2000:]
                row = service.queue.get(owner, job)
                assert row["status"] == "needs_input", (
                    row["status"],
                    row["error_code"],
                )
                assert (
                    service.queue.store.result(owner, row["engine_job"])["framework"]
                    == "rust"
                )
                assert service.queue.public(owner, job)["answer"] == "請提供會議日期。"
            with workflow.bind():
                attachment = service.queue.submit(
                    owner,
                    subject,
                    str(uuid.uuid4()),
                    str(uuid.uuid4()),
                    "相容執行器才可認領的附件",
                    [("memo.txt", b"fixture attachment")],
                )
                following = submit(owner, subject, "依同帳號順序等待附件工作")
            rc, _, err = await worker()
            assert rc == 0, err.decode()[-2000:]
            assert service.queue.get(owner, attachment)["status"] == "queued"
            assert service.queue.get(owner, following)["status"] == "queued"
            assert len(calls) == 2 and not trap.with_suffix(".started").exists()
            print(
                "Standalone Rust worker completed both queue jobs with no compatibility scripts or interpreter access."
            )
            return

        with workflow.bind():
            old = submit(owner, subject, "舊有 v31 可恢復工作的問題")
            row = service.queue.claim()
            assert row["id"] == old
            await service._run_claimed(row)
            previous = service.queue.public(owner, old)
            assert previous["status"] == "error" and previous["resumable"], previous
            old_engine = service.queue.get(owner, old)["engine_job"]
            service.queue.resume(owner, subject, old)
            fresh = submit(owner, subject, "排在恢復工作之後的新問題")
            revoked = submit(str(uuid.uuid4()), "other-subject", "已撤除帳號")
            cancelled = submit(owner, subject, "已取消問題")
            assert service.queue.request_cancel(owner, cancelled)
            stale = submit("interrupted", "stale-sub", "不可自動重送")
            service.queue.update(stale, status="running")
        assert len(calls) == 1

        # Deny the v31 interpreter a direct TCP connection to this mock model. Rust must own the
        # network connection for the legacy resume and all default specialist turns below.
        private_python = directory.parent / "graph-python"
        blocked_port = server.addresses[0][1]
        private_python.write_text(f"""#!{sys.executable}
import os
import sys
tracker=os.environ.get("FIXTURE_SWEEP_TRACKER")
if tracker:
    from company_agent.api.source_snapshots import SourceSnapshots
    original_sweep=SourceSnapshots.sweep
    def observed_sweep(self,*args,**kwargs):
        with open(tracker,"a") as stream:
            stream.write("legacy\\n")
        return original_sweep(self,*args,**kwargs)
    SourceSnapshots.sweep=observed_sweep
    if os.environ.get("FIXTURE_DIFFERENT_SWEEP_SCOPE"):
        os.environ["COMPANY_AGENT_NATIVE_SWEEP_SCOPE"]='["different","/unowned"]'
def audit(event,args):
    if event=='socket.connect' and isinstance(args[1],tuple) and args[1][1]=={blocked_port}:
        raise RuntimeError('the fixture requires the Rust model transport')
sys.addaudithook(audit)
assert sys.argv[1:3]==['-u','-c']
exec(compile(sys.argv[3],'<graph-executor>','exec'),dict(__name__='__main__'))
""")
        private_python.chmod(0o700)

        async def parallel_suite():
            from parallel_worker_contract import parallel_roles
            from role_history_contract import role_history

            def fail_after_compaction():
                nonlocal fail_after_summary
                fail_after_summary = True

            await parallel_roles(
                config,
                workflow,
                service,
                submit,
                worker,
                private_python,
                owner,
                subject,
                batch_upstream,
            )
            await role_history(
                config,
                workflow,
                service,
                worker,
                private_python,
                owner,
                subject,
                calls,
                delegated,
                fail_after_compaction,
            )

        # Validate the PostgreSQL session lock against the original Python implementation.
        with service.queue.store.mutex("worker"):
            rc, _, err = await worker("--python", str(private_python))
            assert (
                rc != 0
                and b"already held" in err
                and service.queue.get(owner, old)["status"] == "queued"
            )
        snapshots = service.queue.snapshots

        def old_snapshot(label):
            with snapshots.prepare([(label, b"synthetic orphan")]) as (key, _):
                pass
            os.utime(snapshots.marker(key), (time.time() - 90000,) * 2)
            return key

        mixed_orphan = old_snapshot("mixed-owned.txt")
        tracker = directory.parent / "snapshot-sweep-trace"
        os.environ["FIXTURE_SWEEP_TRACKER"] = str(tracker)
        try:
            rc, out, err = await worker("--python", str(private_python))
            assert rc == 0, (out.decode()[-1800:], err.decode()[-1800:])
            assert not tracker.exists(), (
                "legacy sweep ran for the matched scope",
                out.decode()[-500:],
                err.decode()[-1000:],
            )
            # The ready worker may claim its first queue item during the sweep's
            # nonblocking SQL mutation-lock probe. Repeat a bounded pass while idle.
            if (snapshots.root / mixed_orphan).exists():
                rc, out, err = await worker("--python", str(private_python))
                assert rc == 0, err
            assert not (snapshots.root / mixed_orphan).exists(), (
                "orphan remains",
                snapshots.namespace,
                err.decode()[-1000:],
            )
            assert not tracker.exists()
            # When the child computes another scope, leave its original maintenance
            # in charge even if the parent has a supported local graph engine.
            fallback_orphan = old_snapshot("mixed-fallback.txt")
            os.environ["FIXTURE_DIFFERENT_SWEEP_SCOPE"] = "1"
            rc, out, err = await worker("--python", str(private_python))
            assert rc == 0, (out.decode()[-1800:], err.decode()[-1800:])
            assert tracker.read_text().splitlines() == ["legacy"]
            assert not (snapshots.root / fallback_orphan).exists()
        finally:
            os.environ.pop("FIXTURE_SWEEP_TRACKER", None)
            os.environ.pop("FIXTURE_DIFFERENT_SWEEP_SCOPE", None)
        resumed = service.queue.public(owner, old)
        new = service.queue.public(owner, fresh)
        assert (
            resumed["status"] == "needs_input"
            and resumed["answer"] == "請提供會議日期。"
        ), resumed
        assert new["status"] == "needs_input" and new["answer"] == resumed["answer"], (
            new
        )
        assert service.queue.get(owner, old)["engine_job"] == old_engine
        assert service.queue.store.attempts(old_engine) == 2
        assert service.queue.get("interrupted", stale)["status"] == "interrupted"
        assert service.queue.get(owner, cancelled)["status"] == "cancelled"
        with service.queue.store.db() as db:
            assert db.execute(
                "SELECT status FROM web_jobs WHERE id=%s", (revoked,)
            ).fetchone() == ("error",)
            assert (
                db.execute(
                    "SELECT count(*) FROM checkpoints WHERE thread_id=%s", (old_engine,)
                ).fetchone()[0]
                > 2
            )
            assert (
                db.execute(
                    "SELECT count(*) FROM checkpoint_blobs WHERE thread_id=%s AND type LIKE '%%+aes'",
                    (old_engine,),
                ).fetchone()[0]
                > 0
            )
        assert service.queue.store.result(owner, old_engine)["framework"] == "langgraph"
        new_engine = service.queue.get(owner, fresh)["engine_job"]
        assert service.queue.store.result(owner, new_engine)["framework"] == "rust"
        service.queue.update(
            old,
            status="running",
            progress="fixture crash between graph and queue commits",
        )
        # A real Python-created orphan uses the exact same DSN/schema namespace and marker flock.
        snapshots = service.queue.snapshots
        with snapshots.prepare([("orphan.txt", b"synthetic orphan")]) as (orphan, _):
            pass
        os.utime(snapshots.marker(orphan), (time.time() - 90000,) * 2)
        with snapshots.prepare([("new.txt", b"fresh snapshot")]) as (recent, _):
            pass
        with workflow.bind():
            pure = submit(owner, subject, "無 Python 的新工作")
        rc, out, err = await worker(
            "--native-only", "--python", "/not-installed/no-python"
        )
        assert rc == 0, (rc, out.decode()[-1000:], err.decode()[-1000:])
        assert (
            not (snapshots.root / orphan).exists()
            and not snapshots.marker(orphan).exists()
        )
        assert (
            snapshots.root / recent / "input_1.txt"
        ).read_bytes() == b"fresh snapshot"
        assert (
            service.queue.get(owner, old)["status"] == "needs_input"
            and service.queue.store.attempts(old_engine) == 2
        )
        pure_engine = service.queue.get(owner, pure)["engine_job"]
        assert service.queue.store.result(owner, pure_engine)["framework"] == "rust"
        assert service.queue.public(owner, pure)["answer"] == resumed["answer"]
        assert len(calls) == 4
        if sys.argv[2:] == ["--parallel"]:
            await parallel_suite()
            print("Parallel worker contracts passed.")
            return
        with service.queue.store.db() as db:
            sealed = db.execute(
                "SELECT body FROM rust_agent_chat_v1 WHERE owner=%s AND job=%s",
                (owner, pure_engine),
            ).fetchone()[0]
            assert len(sealed) > 48 and "無 Python".encode() not in bytes(sealed)
        assert "舊有 v31" in str(calls[1]["messages"])
        assert "新問題" in str(calls[2]["messages"])
        with workflow.bind():
            duplicate = submit(owner, subject, "入列後本人 OIDC 綁定出現歧義")
        duplicate_link(True)
        offset = len(calls)
        try:
            rc, _, err = await worker(
                "--native-only", "--python", "/not-installed/no-python"
            )
            assert (
                rc == 0
                and service.queue.public(owner, duplicate)["status"] == "error"
                and len(calls) == offset
            ), err
        finally:
            duplicate_link(False)
        # Explicitly resume an interrupted native call in the same durable engine job.
        with workflow.bind():
            needs_retry = submit(owner, subject, "需要人員明確恢復")
        first_fail = True
        rc, _, err = await worker(
            "--native-only", "--python", "/not-installed/no-python"
        )
        assert rc == 0, err
        retry_engine = service.queue.get(owner, needs_retry)["engine_job"]
        assert service.queue.public(owner, needs_retry)["status"] == "error"
        assert service.queue.store.attempts(retry_engine) == 1
        service.queue.resume(owner, subject, needs_retry)
        rc, _, err = await worker(
            "--native-only", "--python", "/not-installed/no-python"
        )
        assert (
            rc == 0
            and service.queue.get(owner, needs_retry)["engine_job"] == retry_engine
        ), err
        assert service.queue.store.attempts(retry_engine) == 2
        assert service.queue.public(owner, needs_retry)["status"] == "needs_input"
        # In-flight cancellation stops the waiting transport and a later completion cannot overwrite cancellation.
        hold_task = "在模型執行期間取消"
        with workflow.bind():
            in_flight = submit(owner, subject, hold_task)
        with socket.socket() as port:
            port.bind(("127.0.0.1", 0))
            socket_addr = port.getsockname()
        metric_base = f"http://127.0.0.1:{socket_addr[1]}"
        os.environ["RUST_AGENT_WORKER_METRICS_LISTEN"] = f"127.0.0.1:{socket_addr[1]}"
        proc = asyncio.create_task(
            worker("--native-only", "--python", "/not-installed/no-python")
        )
        await asyncio.wait_for(call_started.wait(), 15)
        async with aiohttp.ClientSession() as client:
            async with client.get(metric_base + "/capacity") as response:
                snapshot = await response.json()
                assert (
                    response.status == 200
                    and snapshot["company_agent"]["active"] == 1
                    and snapshot["models"]["active"] == 1
                ), snapshot
            async with client.get(
                metric_base + "/capacity",
                headers={"Origin": "https://untrusted.invalid"},
            ) as response:
                assert response.status == 403
        assert service.queue.request_cancel(owner, in_flight)
        rc, _, err = await proc
        assert (
            rc == 0 and service.queue.get(owner, in_flight)["status"] == "cancelled"
        ), err
        hold_task = None
        del os.environ["RUST_AGENT_WORKER_METRICS_LISTEN"]
        # A killed worker cannot silently replay an uncertain paid call.
        hold_task = "終止持有 lease 的程序"
        call_started.clear()
        with workflow.bind():
            crashed = submit(owner, subject, hold_task)
        n = len(calls)
        child = await asyncio.create_subprocess_exec(
            sys.argv[1],
            "--native-only",
            "--python",
            "/not-installed/no-python",
            stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.PIPE,
        )
        try:
            await asyncio.wait_for(call_started.wait(), 15)
            child.kill()
            await child.wait()
        finally:
            if child.returncode is None:
                child.kill()
                await child.wait()
        hold_task = None
        engine_id = service.queue.get(owner, crashed)["engine_job"]
        rc, _, err = await worker(
            "--native-only", "--python", "/not-installed/no-python"
        )
        assert (
            rc == 0
            and service.queue.get(owner, crashed)["status"] == "interrupted"
            and len(calls) == n + 1
        ), err
        assert service.queue.store.attempts(engine_id) == 1
        service.queue.resume(owner, subject, crashed)
        rc, _, err = await worker(
            "--native-only", "--python", "/not-installed/no-python"
        )
        assert (
            rc == 0
            and service.queue.public(owner, crashed)["status"] == "needs_input"
            and len(calls) == n + 2
        ), err
        assert service.queue.store.attempts(engine_id) == 2
        # The native graph preserves an encrypted summary and its paid receipt over a subsequent explicit resume.
        history = [
            {"id": str(uuid.uuid4()), "role": role, "content": prefix * 400}
            for role, prefix in [
                ("user", "會議前文"),
                ("assistant", "討論事項"),
                ("user", "既有數值"),
                ("assistant", "歷史答覆"),
            ]
        ]
        frames = []
        for implementation in ["original", "native"]:
            with workflow.bind():
                long = service.queue.submit(
                    owner,
                    subject,
                    str(uuid.uuid4()),
                    str(uuid.uuid4()),
                    "請指出還缺少哪項資訊。",
                    [],
                    conversation=history,
                )
                offset = len(calls)
                if implementation == "original":
                    await service._run_claimed(service.queue.claim())
                else:
                    rc, _, err = await worker(
                        "--native-only", "--python", "/not-installed/no-python"
                    )
                    assert rc == 0, err
                result = service.queue.public(owner, long)
                assert result["status"] == "needs_input" and len(calls) == offset + 2, (
                    result
                )
                k = service.queue.get(owner, long)["engine_job"]
                assert service.queue.store.attempts(k) == 2
                detail = service.queue.store.result(owner, k)
                assert detail["usage"] == {"input_tokens": 70, "output_tokens": 11}, (
                    detail["usage"]
                )
                frames.append(calls[offset:])
        assert frames[0][0]["messages"] == frames[1][0]["messages"], (
            "summary input parity"
        )
        assert frames[0][1]["messages"] == frames[1][1]["messages"], (
            "summary outcome parity"
        )
        fail_after_summary = True
        with workflow.bind():
            saved = service.queue.submit(
                owner,
                subject,
                str(uuid.uuid4()),
                str(uuid.uuid4()),
                "摘要後恢復",
                [],
                conversation=history,
            )
        offset = len(calls)
        rc, _, err = await worker(
            "--native-only", "--python", "/not-installed/no-python"
        )
        assert (
            rc == 0
            and service.queue.public(owner, saved)["status"] == "error"
            and len(calls) == offset + 2
        )
        saved_id = service.queue.get(owner, saved)["engine_job"]
        service.queue.resume(owner, subject, saved)
        rc, _, err = await worker(
            "--native-only", "--python", "/not-installed/no-python"
        )
        assert (
            rc == 0
            and service.queue.public(owner, saved)["status"] == "needs_input"
            and len(calls) == offset + 3
        )
        assert "tools" in calls[-1] and service.queue.store.attempts(saved_id) == 3
        with service.queue.store.db() as db:
            assert db.execute(
                "SELECT count(*) FROM tool_receipts WHERE owner=%s AND job=%s AND name='compact_conversation'",
                (owner, saved_id),
            ).fetchone() == (1,)
        with workflow.bind():
            correction = submit(owner, subject, "驗證工具修正")
        offset = len(calls)
        rc, _, err = await worker(
            "--native-only", "--python", "/not-installed/no-python"
        )
        assert rc == 0, err
        k = service.queue.get(owner, correction)["engine_job"]
        corrected = service.queue.store.result(owner, k)
        assert corrected["status"] == "needs_input" and len(calls) == offset + 2
        assert (
            corrected["model_steps"] == 2
            and len(corrected["model_calls"]) == 2
            and len(corrected["tool_feedback"]) == 1
        ), corrected
        assert calls[-1]["messages"][-1]["role"] == "tool"
        # Vertex/LiteLLM providers require adjusted tool schemas and signed canonical IDs in both
        # assistant and tool messages. Compare the original graph's complete wire turns.
        import re
        from copy import deepcopy

        baseline_config = config.read_text()
        gem_cfg = json.loads(baseline_config)
        gem_cfg["role_models"] = {"coordinator": {"model": "gemini-fixture"}}
        config.write_text(json.dumps(gem_cfg))
        gem_service = create_service()
        gem_turns = []
        for runner in ["v31", "native"]:
            with workflow.bind():
                gem_job = submit(owner, subject, "Gemini 驗證工具修正")
                start = len(calls)
                if runner == "v31":
                    await gem_service._run_claimed(gem_service.queue.claim())
                else:
                    rc, _, err = await worker(
                        "--native-only", "--python", "/not-installed/no-python"
                    )
                    assert rc == 0, err
            view = service.queue.public(owner, gem_job)
            assert view["status"] == "needs_input" and len(calls) == start + 2, (
                runner,
                view,
                len(calls) - start,
            )
            turn = deepcopy(calls[start:])
            assert all(r["model"] == "gemini-fixture" for r in turn)
            assert "Server-enforced limits: maxItems=" in str(turn[0]["tools"])
            c = turn[1]["messages"][-2]["tool_calls"][0]
            last = turn[1]["messages"][-1]
            assert (
                re.fullmatch(r"call_[a-f0-9]{32}_1_0__thought__A{220}", c["id"])
                and c["id"] == last["tool_call_id"]
            )
            c["id"] = last["tool_call_id"] = "canonical-job-1-0"
            gem_turns.append(turn)
        assert gem_turns[0] == gem_turns[1], [
            (i, k, gem_turns[0][i][k], gem_turns[1][i].get(k))
            for i in range(2)
            for k in gem_turns[0][i]
            if gem_turns[0][i][k] != gem_turns[1][i].get(k)
        ]
        with workflow.bind():
            switched = submit(owner, subject, "Gemini 驗證工具修正後明確恢復")
        gemini_interrupt = True
        start = len(calls)
        rc, _, err = await worker(
            "--native-only", "--python", "/not-installed/no-python"
        )
        assert (
            rc == 0
            and service.queue.public(owner, switched)["status"] == "error"
            and len(calls) == start + 2
        ), err
        prior = calls[-1]["messages"][-2]["tool_calls"][0]["id"]
        service.queue.resume(owner, subject, switched)
        rc, _, err = await worker(
            "--native-only", "--python", "/not-installed/no-python"
        )
        assert (
            rc == 0
            and service.queue.public(owner, switched)["status"] == "needs_input"
            and len(calls) == start + 3
        ), err
        assert prior == calls[-1]["messages"][-1]["tool_call_id"]
        config.write_text(baseline_config)
        # Cut the original v31 path between its committed encrypted terminal and its materialized jobs.result.
        from unittest.mock import patch

        from company_agent.runtime.storage import Store

        original_results = {}

        def crash_before_finish(_store, _owner, job, status, result):
            if status != "error":
                original_results[job] = (status, result)
            raise RuntimeError("fixture crash before graph result projection")

        async def terminal_crash():
            with workflow.bind(), patch.object(Store, "finish", crash_before_finish):
                interrupted = submit(owner, subject, "原始終點已儲存，尚未回報")
                await service._run_claimed(service.queue.claim())
                engine = service.queue.get(owner, interrupted)["engine_job"]
                assert engine in original_results
                assert service.queue.store.result(owner, engine)["status"] == "running"
                return interrupted, engine

        genuine, engine = await terminal_crash()
        broken, other = await terminal_crash()
        for row_id in (genuine, broken):
            service.queue.update(row_id, status="running")
        with service.queue.store.db() as db:
            changed = db.execute(
                "UPDATE checkpoint_blobs SET blob=set_byte(blob,20,get_byte(blob,20) # 1) WHERE thread_id=%s AND channel='billing_identity'",
                (other,),
            )
            assert changed.rowcount >= 1
        offset = len(calls)
        rc, _, err = await worker(
            "--native-only", "--python", "/not-installed/no-python"
        )
        assert rc == 0, err
        assert len(calls) == offset and service.queue.store.attempts(engine) == 1
        assert service.queue.public(owner, genuine)["status"] == "needs_input", (
            service.queue.public(owner, genuine)
        )
        restored = service.queue.store.result(owner, engine)
        expected_status, expected_detail = original_results[engine]
        assert restored["status"] == expected_status
        assert {k: restored.get(k) for k in expected_detail} == expected_detail, {
            k: (restored.get(k), v)
            for k, v in expected_detail.items()
            if restored.get(k) != v
        }
        assert (
            service.queue.get(owner, broken)["status"] != "needs_input"
            and service.queue.store.result(owner, other)["status"] == "running"
        )

        service.queue.update(
            broken,
            status="interrupted",
            progress="fixture released earlier owner-running claim",
        )

        # A normal, typed delegated v31 workflow uses Rust-generated real Office bytes. The graph still owns
        # the persisted proposal/approval, reviewer receipt, origin-bound file tree and model billing.
        # These are the exact stdin/stdout payloads used for real v31 spreadsheet and UTF-8 source operations.
        async def native_tool(operation, arguments):
            proc = await asyncio.create_subprocess_exec(
                sys.argv[1],
                "--office-stdio",
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
            )
            stdout, stderr = await proc.communicate(
                json.dumps({"operation": operation, "args": arguments}).encode()
            )
            assert proc.returncode == 0, stderr
            return json.loads(stdout)

        import base64
        import io

        from openpyxl import load_workbook

        from company_agent.services.office import documents

        wb_args = {"sheets": [{"name": "測試", "rows": [["=1+2", "會議"], [42, True]]}]}
        encoded = await native_tool("spreadsheet", wb_args)
        workbook = load_workbook(io.BytesIO(base64.b64decode(encoded["binary"])))
        assert (
            workbook.active["A1"].data_type == "s"
            and workbook.active["A1"].value == "=1+2"
        )
        assert workbook.active["A2"].value == 42 and workbook.active["B2"].value is True
        source = "\ufeff甲\r\n乙\u2028丙\x85\n".encode()
        blocks = await native_tool(
            "extract", {"suffix": ".txt", "data": base64.b64encode(source).decode()}
        )
        assert blocks["blocks"] == documents.extract(source, ".txt")
        from role_worker_contract import roles

        def fail_next():
            nonlocal first_fail
            first_fail = True

        def set_delay(value):
            nonlocal delay_ms
            delay_ms = value

        await roles(
            config,
            workflow,
            service,
            submit,
            worker,
            private_python,
            owner,
            subject,
            calls,
            delegated,
            fail_next,
            set_delay,
            sys.argv[3]
            if len(sys.argv) == 4 and sys.argv[2] == "--benchmark-roles"
            else None,
        )
        await parallel_suite()
        original_config = config.read_text()
        project = directory.parent / "project"
        project.mkdir()
        settings = json.loads(original_config)
        settings.update(
            {
                "orchestration_mode": "delegated",
                "roots": [
                    {
                        "name": "project",
                        "path": str(project),
                        "readers": [owner],
                        "writers": [owner],
                        "model_access": True,
                    }
                ],
            }
        )
        config.write_text(json.dumps(settings))
        # The same authorized, attachment-free delegated request may complete directly OR enter a child.
        # Admission must support both outcomes before the first paid coordinator call.
        direct_args = {
            "outcome": "completed",
            "summary": "確認會議資料。",
            "artifact_ids": [],
        }
        same_instruction = "用一句話說明工作重點。"
        first_requests = []
        for route in ["direct", "specialist"]:
            if route == "specialist":
                delegated.extend(
                    [
                        ("delegate_knowledge", {"task": "用一句話整理工作重點。"}),
                        ("complete_assignment", direct_args),
                    ]
                )
            delegated.append(("complete_job", direct_args))
            with workflow.bind():
                pair = submit(owner, subject, same_instruction)
            offset = len(calls)
            rc, out, err = await worker("--python", str(private_python))
            paired = service.queue.public(owner, pair)
            assert rc == 0 and paired["status"] == "done" and not delegated, (
                route,
                paired,
                err[-600:],
            )
            pair_id = service.queue.get(owner, pair)["engine_job"]
            pair_detail = service.queue.store.result(owner, pair_id)
            expected_roles = (
                ["coordinator"]
                if route == "direct"
                else ["coordinator", "knowledge", "coordinator"]
            )
            assert pair_detail[
                "agent_visits"
            ] == expected_roles and service.queue.store.attempts(pair_id) == len(
                expected_roles
            )
            assert len(calls) - offset == len(expected_roles)
            first_requests.append(calls[offset])
            if route == "specialist":
                with service.queue.store.db() as db:
                    assert (
                        db.execute(
                            "SELECT COUNT(*) FROM checkpoints WHERE thread_id=%s AND checkpoint_ns<>''",
                            (pair_id,),
                        ).fetchone()[0]
                        > 0
                    )
        assert first_requests[0] == first_requests[1]
        names = {t["function"]["name"] for t in first_requests[0]["tools"]}
        assert (
            len(names) == 11
            and {
                "delegate_knowledge",
                "plan_delivery",
                "supersede_artifact",
                "validate_delivery",
                "complete_job",
            }
            <= names
        )
        assert len([name for name in names if name.startswith("delegate_")]) == 7

        with workflow.bind():
            duplicate = submit(owner, subject, "委派工作入列後綁定出現歧義")
        duplicate_link(True)
        offset = len(calls)
        try:
            rc, _, err = await worker("--python", str(private_python))
            assert (
                rc == 0
                and service.queue.public(owner, duplicate)["status"] == "error"
                and len(calls) == offset
            ), err
        finally:
            duplicate_link(False)
        with workflow.bind():
            limited = submit(owner, subject, "委派收到單次 429")
        rc, _, err = await worker("--python", str(private_python))
        assert (
            rc == 0
            and len(calls) == offset + 1
            and service.queue.public(owner, limited)["status"] == "error"
        ), err
        limit_id = service.queue.get(owner, limited)["engine_job"]
        assert (
            service.queue.store.attempts(limit_id) == 1
            and "429" in service.queue.store.result(owner, limit_id)["answer"]
        )
        with workflow.bind():
            cancel_relay = submit(owner, subject, "等待 Rust 委派傳輸")
        call_started.clear()
        pending = asyncio.create_task(worker("--python", str(private_python)))
        await asyncio.wait_for(call_started.wait(), 20)
        assert service.queue.request_cancel(owner, cancel_relay)
        await asyncio.wait_for(relay_disconnected.wait(), 8)
        rc, _, err = await pending
        assert (
            rc == 0
            and len(calls) == offset + 2
            and service.queue.public(owner, cancel_relay)["status"] == "cancelled"
        ), err

        def artifact_id():
            with service.queue.store.db() as db:
                return db.execute(
                    "SELECT id FROM artifacts WHERE owner=%s AND name='handout.docx'",
                    (owner,),
                ).fetchone()[0]

        def assignment():
            return {
                "outcome": "completed",
                "summary": "文件已建立。",
                "artifact_ids": [artifact_id()],
            }

        delegated.extend(
            [
                ("plan_delivery", {"files": [{"name": "handout.docx"}]}),
                ("delegate_document", {"task": "依規格建立文件並提案存回 project。"}),
                (
                    "create_word",
                    {
                        "name": "handout.docx",
                        "title": "核准測試",
                        "paragraphs": [{"text": "保留的真實草稿", "heading": False}],
                    },
                ),
                (
                    "propose_publish",
                    lambda: {
                        "artifact_id": artifact_id(),
                        "root": "project",
                        "path": "published.docx",
                    },
                ),
            ]
        )
        with workflow.bind():
            office = submit(owner, subject, "建立 handout.docx 並提案存回 project。")
        rc, out, err = await worker("--python", str(private_python))
        view = service.queue.public(owner, office)
        assert rc == 0 and view["status"] == "awaiting_approval" and not delegated, (
            rc,
            view,
            delegated,
            err.decode()[-1000:],
        )
        before_recover = len(calls)
        service.queue.update(
            office,
            status="running",
            progress="fixture crash after graph proposal commit",
        )
        rc, _, err = await worker("--python", str(private_python))
        assert (
            rc == 0
            and service.queue.public(owner, office)["status"] == "awaiting_approval"
            and len(calls) == before_recover
        )
        assert not (project / "published.docx").exists()
        aid = artifact_id()
        _, digest, doc = service.queue.store.read_artifact(
            owner, aid, service.queue.get(owner, office)["engine_job"]
        )
        import io

        assert hashlib.sha256(doc).hexdigest() == digest
        from zipfile import ZipFile

        with ZipFile(io.BytesIO(doc)) as archive:
            assert "保留的真實草稿" in archive.read("word/document.xml").decode()
            assert "DFKai-SB" in archive.read("word/styles.xml").decode()
        native_blocks = await native_tool(
            "extract", {"suffix": ".docx", "data": base64.b64encode(doc).decode()}
        )
        assert native_blocks["blocks"] == documents.extract(doc, ".docx")
        decision = {
            "proposal_id": view["proposals"][0]["proposal_id"],
            "decision": "approve",
        }
        service.queue.resume(owner, subject, office, decision)
        delegated.extend(
            [
                ("complete_assignment", assignment),
                ("delegate_reviewer", {"task": "讀取與核對已建立文件。"}),
                ("inspect_artifact", {"artifact_id": aid}),
                ("complete_assignment", assignment),
                ("complete_job", assignment),
            ]
        )
        rc, out, err = await worker("--python", str(private_python))
        view = service.queue.public(owner, office)
        assert rc == 0 and view["status"] == "done" and not delegated, (
            rc,
            view,
            delegated,
            err.decode()[-1000:],
        )
        assert (project / "published.docx").read_bytes() == doc
        config.write_text(original_config)
        if len(sys.argv) == 4 and sys.argv[2] == "--benchmark":
            # PostgreSQL records the precise terminal update on both implementations, in the same place.
            with service.queue.store.db() as db:
                db.execute(
                    "CREATE TABLE worker_benchmark_times (id text primary key, elapsed_ms double precision not null)"
                )
                db.execute("""CREATE FUNCTION worker_benchmark_finish() RETURNS trigger LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
                     BEGIN
                       IF OLD.status='running' AND NEW.status='needs_input' THEN
                         INSERT INTO worker_benchmark_times VALUES(NEW.id,(extract(epoch from clock_timestamp())-NEW.started)*1000);
                       END IF;
                       RETURN NEW;
                     END $$""")
                db.execute(
                    "CREATE TRIGGER record_worker_benchmark AFTER UPDATE OF status ON web_jobs FOR EACH ROW EXECUTE FUNCTION worker_benchmark_finish()"
                )
            report = []
            requests = {}
            runs = 40
            fixture_instruction = "請指出會議還缺少哪項資訊。"
            for latency in (0, 100, 1000):
                delay_ms = latency
                schedule = ["python_v31", "rust_durable"] * runs
                random.Random(1743 + latency).shuffle(schedule)
                samples = {"python_v31": [], "rust_durable": []}
                for index, arm in enumerate(
                    ["python_v31", "rust_durable"] * 3 + schedule
                ):
                    with workflow.bind():
                        queue_id = submit(owner, subject, fixture_instruction)
                        before = len(calls)
                        if arm == "python_v31":
                            row = await asyncio.to_thread(service.queue.claim)
                            assert row["id"] == queue_id
                            await service._run_claimed(row)
                        else:
                            rc, out, err = await worker(
                                "--native-only", "--python", "/not-installed/no-python"
                            )
                            assert rc == 0, (out, err)
                    assert len(calls) == before + 1
                    assert (
                        service.queue.public(owner, queue_id)["answer"]
                        == "請提供會議日期。"
                    )
                    with service.queue.store.db() as db:
                        elapsed = float(
                            db.execute(
                                "SELECT elapsed_ms FROM worker_benchmark_times WHERE id=%s",
                                (queue_id,),
                            ).fetchone()[0]
                        )
                    frame = calls[-1]
                    normalized = json.dumps(
                        frame, sort_keys=True, separators=(",", ":"), ensure_ascii=False
                    ).encode()
                    metadata = {
                        "keys": sorted(frame),
                        "message_bytes": len(
                            json.dumps(
                                frame["messages"],
                                separators=(",", ":"),
                                ensure_ascii=False,
                            ).encode()
                        ),
                        "body_sha256": hashlib.sha256(normalized).hexdigest(),
                    }
                    assert metadata == requests.setdefault(arm, metadata), (
                        arm,
                        metadata,
                        requests,
                    )
                    if index >= 6:
                        samples[arm].append(round(elapsed, 3))
                stats = {
                    arm: {
                        "p50_ms": round(statistics.median(v), 3),
                        "p95_ms": sorted(v)[math.ceil(0.95 * len(v)) - 1],
                    }
                    for arm, v in samples.items()
                }
                report.append(
                    {
                        "fixture_delay_ms": latency,
                        "samples_per_arm": runs,
                        **stats,
                        "samples_ms": samples,
                    }
                )
            Path(sys.argv[3]).write_text(
                json.dumps(
                    {
                        "scenario": "single typed needs_input, same verified WebUI subject, mandatory complete_job and source-free original queue",
                        "scope": "wall time from original database-backed claim started timestamp to terminal web_jobs update in common PostgreSQL trigger; excludes poll, process startup and post-commit chat publication",
                        "warmups_per_arm_per_delay": 3,
                        "sample_order": "per-delay seeded random interleaving",
                        "http_calls_per_job": 1,
                        "original": "resident Python Service._run_claimed, actual LangGraph v31 checkpoint tables",
                        "rust": "fresh release worker per sample, setup excluded; actual AES-GCM checkpoints and job budgets, no Python child",
                        "build": os.getenv("WORKER_BENCH_BUILD", "debug"),
                        "binary_sha256": hashlib.sha256(
                            Path(sys.argv[1]).read_bytes()
                        ).hexdigest(),
                        "platform": os.uname().release,
                        "python": sys.version.split()[0],
                        "requests": requests,
                        "results": report,
                    },
                    ensure_ascii=False,
                    indent=2,
                )
                + "\n"
            )
        print(
            "Rust dispatcher resumed a real encrypted Python v31 graph, preserved its two attempts, executed the next owned job, honored lease/cancellation and rejected the disabled owner."
        )
    finally:
        await server.cleanup()


asyncio.run(main())
