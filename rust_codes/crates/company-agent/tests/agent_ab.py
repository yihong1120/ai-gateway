"""Controlled one-model-call benchmark. Requires the original Python company-agent environment."""

import argparse
import asyncio
import collections
import hashlib
import importlib.metadata
import json
import math
import os
import platform
import random
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

import aiohttp.web
import psycopg

from company_agent.config import Settings
from company_agent.evals.sandbox import make_state_directory
from company_agent.runtime.execution import DocumentAgent
from company_agent.runtime.models import GatewayModel, close_model

TASK = "請直接回答「完成」。"
ANSWER = "完成"
MODEL = "fixture-local"
KEY = "synthetic-benchmark"
OWNER = "bench-user"


def describe(values):
    values = sorted(values)
    return {
        "p50_ms": round(statistics.median(values), 3),
        "p95_ms": round(values[math.ceil(len(values) * 0.95) - 1], 3),
        "mean_ms": round(statistics.mean(values), 3),
    }


class Fixture:
    def __init__(self):
        self.delay = 0
        self.calls = []

    async def complete(self, request):
        assert request.headers["Authorization"] == "Bearer " + KEY
        payload = await request.json()
        assert payload["model"] == MODEL
        assert payload.get("stream") in (False, None)
        assert not payload.get("tools")
        assert any(
            TASK in str(m.get("content"))
            for m in payload["messages"]
            if m["role"] == "user"
        )
        messages = json.dumps(
            payload["messages"], ensure_ascii=False, separators=(",", ":")
        ).encode()
        options = {k: v for k, v in payload.items() if k != "messages"}
        self.calls.append(
            {
                "options": options,
                "message_bytes": len(messages),
                "roles": [m["role"] for m in payload["messages"]],
            }
        )
        if self.delay:
            await asyncio.sleep(self.delay / 1000)
        return aiohttp.web.json_response(
            {
                "id": "chatcmpl-fixed",
                "object": "chat.completion",
                "created": 1,
                "model": MODEL,
                "choices": [
                    {
                        "index": 0,
                        "message": {"role": "assistant", "content": ANSWER},
                        "finish_reason": "stop",
                    }
                ],
                "usage": {
                    "prompt_tokens": 20,
                    "completion_tokens": 1,
                    "total_tokens": 21,
                },
            }
        )


async def run(args):
    fixture = Fixture()
    app = aiohttp.web.Application()
    app.router.add_post("/v1/chat/completions", fixture.complete)
    runner = aiohttp.web.AppRunner(app, access_log=None)
    await runner.setup()
    site = aiohttp.web.TCPSite(runner, "127.0.0.1", 0)
    await site.start()
    port = runner.addresses[0][1]
    base = f"http://127.0.0.1:{port}/v1"
    model = GatewayModel(base, KEY, MODEL)
    assert os.environ["COMPANY_AGENT_DB_SCHEMA"] == "company_agent_benchmark"
    dsn = os.environ["COMPANY_AGENT_DATABASE_URL"]
    assert "host=/" in dsn, (
        "Use the disposable Unix-socket cluster created by agent-ab.sh."
    )
    with tempfile.TemporaryDirectory() as scratch:
        state = Path(scratch) / "agent"
        make_state_directory(state)
        agent = DocumentAgent(
            Settings(state_dir=str(state), orchestration_mode="chat", max_steps=4),
            model,
        )
        proc = await asyncio.create_subprocess_exec(
            str(args.binary),
            str(port),
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
        )

        async def rust():
            proc.stdin.write((TASK + "\n").encode())
            await proc.stdin.drain()
            r = json.loads(await asyncio.wait_for(proc.stdout.readline(), 30))
            assert r["answer"] == ANSWER
            return r["elapsed_ms"]

        async def python():
            start = time.perf_counter_ns()
            result = await agent.run(OWNER, TASK)
            elapsed = (time.perf_counter_ns() - start) / 1e6
            assert result["answer"] == ANSWER, result.get("notices", [])
            return elapsed

        try:
            arms = {"python_graph": python, "rust_agent": rust}
            report = []
            contracts = {}
            for delay in args.delays:
                fixture.delay = delay
                for _ in range(args.warmup):
                    for fn in arms.values():
                        before = len(fixture.calls)
                        await fn()
                        assert len(fixture.calls) - before == 1
                samples = collections.defaultdict(list)
                schedule = ["python_graph", "rust_agent"] * args.runs
                random.Random(314159 + delay).shuffle(schedule)
                for label in schedule:
                    before = len(fixture.calls)
                    samples[label].append(await arms[label]())
                    assert len(fixture.calls) - before == 1
                    call = fixture.calls[-1]
                    contract = contracts.setdefault(
                        label,
                        {
                            "options": call["options"],
                            "roles": call["roles"],
                            "message_bytes_min": call["message_bytes"],
                            "message_bytes_max": call["message_bytes"],
                        },
                    )
                    assert (
                        call["options"] == contract["options"]
                        and call["roles"] == contract["roles"]
                    )
                    contract["message_bytes_min"] = min(
                        contract["message_bytes_min"], call["message_bytes"]
                    )
                    contract["message_bytes_max"] = max(
                        contract["message_bytes_max"], call["message_bytes"]
                    )
                report.append(
                    {
                        "fixture_delay_ms": delay,
                        "samples_per_arm": args.runs,
                        **{k: describe(v) for k, v in samples.items()},
                        "samples_ms": {
                            k: [round(x, 3) for x in v] for k, v in samples.items()
                        },
                    }
                )
            with psycopg.connect(dsn) as db:
                counts = {}
                for name in (
                    "jobs",
                    "checkpoints",
                    "checkpoint_blobs",
                    "model_attempts",
                ):
                    counts[name] = db.execute(
                        f"SELECT count(*) FROM company_agent_benchmark.{name}"
                    ).fetchone()[0]
                pg = db.execute("SHOW server_version").fetchone()[0]
            info = {
                "scenario": "warm serial single-turn coordinator, same user text and fixed assistant text, no tools",
                "task": TASK,
                "answer": ANSWER,
                "model": MODEL,
                "calls_per_completed_job": 1,
                "fixture": "local HTTP, fixed synthetic usage",
                "warmup_per_arm_per_delay": args.warmup,
                "shuffle_seed_base": 314159,
                "requests": contracts,
                "totals_including_warmup": {
                    "model_http_calls": len(fixture.calls),
                    "python_database_rows": counts,
                },
                "python_scope": "DocumentAgent.run through v31 LangGraph and encrypted PostgreSQL checkpoints, budgets and result storage",
                "rust_scope": "Agent.run in memory with held-open reqwest client; includes no durable worker, checkpoint or database writes",
                "timing_scope": "Timers start inside the already-running process after driver IPC and end after answer/result; compile, process startup and DB initialization excluded",
                "build": args.build,
                "system": platform.platform(),
                "python": platform.python_version(),
                "python_packages": {
                    n: importlib.metadata.version(n)
                    for n in ("langgraph", "langchain", "langchain-openai", "psycopg")
                },
                "rustc": subprocess.check_output(
                    ["rustc", "--version"], text=True
                ).strip(),
                "postgresql": pg,
                "rust_binary_sha256": hashlib.sha256(
                    args.binary.read_bytes()
                ).hexdigest(),
                "results": report,
            }
            print(json.dumps(info, ensure_ascii=False, indent=2))
        finally:
            proc.stdin.close()
            await proc.wait()
            try:
                await close_model(model)
            finally:
                await runner.cleanup()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--runs", type=int, default=40)
    parser.add_argument("--warmup", type=int, default=4)
    parser.add_argument("--delays", nargs="+", type=int, default=[0, 100])
    parser.add_argument("--build", default="release")
    asyncio.run(run(parser.parse_args()))
