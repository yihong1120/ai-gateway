"""Compare the native Pipe against httpx at the real fixed URL inside an isolated network."""

import asyncio
import json
import os
import subprocess
import sys
import sysconfig
from collections import deque
from pathlib import Path
from unittest.mock import AsyncMock, patch


def container():
    # Mount only source, interpreter, packages, and the built library. The container
    # has its own loopback and cannot reach the developer's LiteLLM on port 4000.
    workspace = Path(__file__).resolve().parents[3]
    repo = workspace.parent
    binds = [
        (Path(sys.base_prefix), "/opt/python"),
        (Path(sysconfig.get_path("purelib")), "/opt/packages"),
        (repo / "examples", "/fixture/examples"),
        (repo / "company_agent", "/fixture/company_agent"),
        (repo / "tests", "/fixture/tests"),
        (workspace / "crates/eip-workbench/host", "/fixture/host"),
        (Path(__file__).resolve(), "/fixture/test.py"),
        (
            workspace / "target/debug/libdocument_workflow.so",
            "/fixture/libdocument_workflow.so",
        ),
    ]
    mounts = [
        item
        for src, dst in binds
        for item in ("--mount", f"type=bind,source={src},target={dst},readonly")
    ]
    subprocess.run(
        [
            "docker",
            "run",
            "--pull=never",
            "--rm",
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--tmpfs",
            "/tmp:rw,noexec,nosuid,size=128m",
            *mounts,
            "--env",
            "PYTHONPATH=/fixture:/fixture/host:/opt/packages",
            "--env",
            "PYTHONDONTWRITEBYTECODE=1",
            "--env",
            "RUST_EIP_DOCUMENT_LIBRARY=/fixture/libdocument_workflow.so",
            "--entrypoint",
            "/opt/python/bin/python3",
            os.environ.get("EIP_TEST_PYTHON_IMAGE", "python:3.14-slim"),
            "/fixture/test.py",
            "isolated",
        ],
        check=True,
    )


async def scenario():
    from tests.eip_webui import load_application_modules

    load_application_modules()
    # Import the canonical WebUI fixture before its dependent feature modules.
    from tests.test_official_document_processor_pipe import PendingClarificationStore

    pending = PendingClarificationStore()
    from native_model import NativeModelTransport
    from official_document_processor_pipe import Pipe

    from examples.official_document_workflow.domain.documents import CloudSemanticSource
    from examples.official_document_workflow.infrastructure.storage.processing_cache import (
        active_requests,
    )
    from examples.official_document_workflow.services.transport import ModelTransport
    from examples.shared.runtime import concurrency

    os.environ.update(
        OFFICIAL_DOCUMENT_LITELLM_API_KEY="dedicated-fixture-key",
        OPENAI_API_KEYS="wrong-personal-grant",
        HTTP_PROXY="http://127.0.0.1:1",
    )
    actual = Pipe(pending=pending)
    actual._usage_owner = "alice"
    native = actual.transport
    assert (
        isinstance(native, NativeModelTransport)
        and actual.clarifications.transport is native
    )
    legacy = ModelTransport(actual._request, actual.parser, native.emit_status)
    key_user = {
        "id": "alice",
        "role": "user",
        "oauth": {"oidc": {"sub": "verified-id"}},
    }
    source = CloudSemanticSource("私有文件 <source>", "native_pdf_text", frozenset())
    wrapped = {
        "output": [
            {"type": "tool_call", "content": []},
            {
                "type": "message",
                "content": [
                    {"type": "output_text", "text": '```json\n{"ok":'},
                    {"type": "text", "text": "true}\n```"},
                ],
            },
        ]
    }
    success = (200, wrapped)
    cut = (
        200,
        {"status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"}},
    )
    entered = asyncio.Event()
    closed = asyncio.Event()
    plans = deque()
    requests = []

    async def serve(r, w):
        try:
            header = await r.readuntil(b"\r\n\r\n")
            first, *lines = header.decode().split("\r\n")
            data = dict(line.split(": ", 1) for line in lines if line)
            headers = {k.lower(): v for k, v in data.items()}
            assert first == "POST /v1/responses HTTP/1.1"
            assert headers["authorization"] == "Bearer dedicated-fixture-key"
            body = json.loads(await r.readexactly(int(headers["content-length"])))
            assert body["litellm_metadata"] == {
                "spend_logs_metadata": {
                    "ai_usage_source": "official_document",
                    "ai_usage_subject": "verified-id",
                }
            }
            assert body["store"] is False and "wrong-personal-grant" not in str(body)
            requests.append(body)
            reply = plans.popleft()
            if reply == "hold":
                entered.set()
                assert await asyncio.wait_for(r.read(), 5) == b""
                closed.set()
                return
            if reply == "disconnect":
                return
            status, value = reply
            data = json.dumps(value, ensure_ascii=False).encode()
            extra = (
                b"Location: http://127.0.0.1:4000/v1/responses\r\n"
                if status == 307
                else b""
            )
            w.write(
                f"HTTP/1.1 {status} Response\r\n".encode()
                + extra
                + f"Content-Length: {len(data)}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n".encode()
                + data
            )
            await w.drain()
        finally:
            w.close()
            await w.wait_closed()

    async def sample(method, actions, *args, **kw):
        count = len(requests)
        plans.extend(actions)
        try:
            value = ("ok", await method(*args, **kw))
        except (ValueError, RuntimeError) as err:
            value = (type(err).__name__, str(err))
        assert not plans, (actions, value)
        return value, requests[count:]

    verify = AsyncMock(return_value=key_user)
    server = await asyncio.start_server(serve, "127.0.0.1", 4000)
    with patch.object(concurrency._webui_imports, "verified_user", verify):
        async with server:

            async def compare(name, actions, *args, **kw):
                left = await sample(getattr(legacy, name), actions, *args, **kw)
                right = await sample(getattr(actual, name), actions, *args, **kw)
                assert left == right, (name, left, right)
                return right

            actual.valves = actual.valves.model_copy(
                update={
                    "cloud_ocr_text_model": "gemini-test",
                    "cloud_ocr_text_max_output_tokens": 3500,
                }
            )
            schema = {"type": "object", "properties": {"ok": {"type": "boolean"}}}
            ok, wire = await compare(
                "analyze_text",
                [cut, success],
                source,
                prompt="fixture developer",
                schema=schema,
            )
            assert ok == ("ok", {"ok": True}) and [
                x["max_output_tokens"] for x in wire
            ] == [3500, 6000]
            assert (
                wire[0]["text"]["format"]["schema"] == schema
                and wire[0]["reasoning"]["effort"]
            )
            assert source.text in wire[0]["input"][1]["content"][0]["text"]
            for response in [
                cut,
                (
                    200,
                    {
                        "status": "incomplete",
                        "incomplete_details": {"reason": "paused"},
                    },
                ),
                (200, {"output_text": '{"a":1} trailing'}),
                (307, {}),
                (401, {}),
                (408, {}),
                (429, {}),
                (500, {}),
                (502, {}),
                (503, {}),
                (504, {}),
                "disconnect",
            ]:
                result, calls = await compare(
                    "analyze_text", [response], source, max_output_tokens=3300
                )
                assert result[0] != "ok" and len(calls) == 1
            _, calls = await compare("analyze_text", [cut, cut], source)
            assert len(calls) == 2
            actual.valves = actual.valves.model_copy(
                update={
                    "cloud_ocr_text_model": "other-test",
                    "cloud_ocr_text_max_output_tokens": 6000,
                }
            )
            _, calls = await compare("analyze_text", [cut], source, schema=schema)
            assert "reasoning" not in calls[0] and calls[0]["text"]["format"] == {
                "type": "json_object"
            }
            for name, args in [
                ("_cloud_instruction_plan_payload", ("請建立提醒",)),
                (
                    "_cloud_pending_reminder_choice_payload",
                    ("兩個", ("2026-11-28", "2026-11-29")),
                ),
            ]:
                value, calls = await compare(name, [success], *args)
                assert (
                    value[0] == "ok"
                    and len(calls) == 1
                    and source.text not in str(calls[0])
                )
                _, calls = await compare(name, [(503, {})], *args)
                assert len(calls) == 1

            class Cache:
                emitter = None

                def __init__(self):
                    self.values = {}

                def key(self, *parts):
                    return json.dumps(parts, sort_keys=True)

                async def get(self, k):
                    return self.values.get(k)

                def put(self, k, v):
                    self.values[k] = v

            shared = Cache()
            token = active_requests.set(shared)
            try:
                first, _ = await sample(
                    legacy.analyze_text, [success], source, schema=schema
                )
                second, calls = await sample(
                    native.analyze_text, [], source, schema=schema
                )
                assert second == first and not calls
            finally:
                active_requests.reset(token)
            # Both implementations must close the in-flight HTTP connection on cancellation.
            for service in (legacy, native):
                count = len(requests)
                entered.clear()
                closed.clear()
                plans.append("hold")
                task = asyncio.create_task(service.analyze_text(source))
                await asyncio.wait_for(entered.wait(), 3)
                task.cancel()
                try:
                    await task
                except asyncio.CancelledError:
                    pass
                else:
                    raise AssertionError("paid work continued after cancellation")
                await asyncio.wait_for(closed.wait(), 4)
                assert not plans and len(requests) == count + 1
            actual.valves = actual.valves.model_copy(
                update={"cloud_ocr_text_max_output_tokens": 3000}
            )
            count = len(requests)
            entered.clear()
            closed.clear()
            plans.extend((cut, "hold"))
            task = asyncio.create_task(actual.analyze_text(source))
            await asyncio.wait_for(entered.wait(), 3)
            task.cancel()
            try:
                await task
            except asyncio.CancelledError:
                pass
            await asyncio.wait_for(closed.wait(), 4)
            assert len(requests) == count + 2
            call = native.factory(
                json.dumps(
                    {
                        "purpose": "analysis",
                        "model": "fixture",
                        "developer": "d",
                        "message": "m",
                        "source": "paddle_layout_ocr",
                        "tokens": 7000,
                        "timeout": 30,
                    }
                ),
                "verified-id",
            )
            plans.append(success)
            assert json.loads(await call.send())["value"] == {"ok": True}
            try:
                await call.send()
            except ValueError:
                pass
            else:
                raise AssertionError("one prepared request performed a second charge")
            assert len(requests) == count + 3
            # A cancelled waiter has made zero paid requests and restores the caller's context.
            gate = asyncio.Semaphore(0)
            with patch.object(concurrency, "MODELS", gate):
                count = len(requests)
                task = asyncio.create_task(actual.analyze_text(source))
                await asyncio.sleep(0.02)
                task.cancel()
                try:
                    await task
                except asyncio.CancelledError:
                    pass
                assert len(requests) == count
            for user in (
                {"role": "user", "id": "bob", "oauth": key_user["oauth"]},
                {"role": "user", "id": "alice", "oauth": {}},
                {"role": "pending", "id": "alice", "oauth": key_user["oauth"]},
                {"role": "user", "id": "alice", "oauth": {"oidc": {"sub": " bad"}}},
                {"role": "user", "id": "alice", "oauth": {"oidc": {"sub": "x" * 256}}},
            ):
                verify.return_value = user
                result, calls = await sample(actual.analyze_text, [], source)
                assert result[0] == "ModelNotStarted" and not calls
            verify.return_value = key_user
            os.environ.pop("OFFICIAL_DOCUMENT_LITELLM_API_KEY")
            denied, calls = await sample(actual.analyze_text, [], source)
            assert denied[0] == "ProcessingError" and not calls
            os.environ["OFFICIAL_DOCUMENT_LITELLM_API_KEY"] = "dedicated-fixture-key"
            for base in [
                "http://localhost:4000/v1",
                "http://127.0.0.1:4000/private/../v1",
                "http://127.0.0.1:4000/v1?secret=bad",
                "http://127.0.0.1:4000/evil",
            ]:
                os.environ["OFFICIAL_DOCUMENT_LITELLM_BASE_URL"] = base
                denied, calls = await sample(actual.analyze_text, [], source)
                assert denied[0] == "ProcessingError" and not calls
    print(
        "Verified native production document model HTTP against original request bodies, verified-subject usage, planner, reminder, 429/5xx/disconnect, cancellation, cache hits, strict service grant and single truncation retry."
    )


if __name__ == "__main__":
    if sys.argv[1:] == ["isolated"]:
        asyncio.run(scenario())
    else:
        container()
