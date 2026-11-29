"""Source-free delegated v31 parity, no-replay handoff and controlled three-call A/B."""

import hashlib
import json
import math
import os
import random
import re
import statistics
import sys
from pathlib import Path


async def roles(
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
    benchmark=None,
):
    from company_agent.api.service import create_service

    raw = config.read_text()
    cfg = json.loads(raw)
    cfg["orchestration_mode"] = "delegated"
    config.write_text(json.dumps(cfg))
    original = create_service()
    store = service.queue.store
    args = {"outcome": "completed", "summary": "核對工作資料。", "artifact_ids": []}
    specialist = ("delegate_knowledge", {"task": "用一句話整理重點。"})
    finish_child = ("complete_assignment", args)
    finish = ("complete_job", args)
    path = [specialist, finish_child, finish]
    instruction = "說明目前工作重點。"

    def add():
        with workflow.bind():
            return submit(owner, subject, instruction)

    async def native():
        rc, _, err = await worker(
            "--native-only", "--python", "/not-installed/no-python"
        )
        assert rc == 0, err

    async def mixed():
        rc, _, err = await worker("--python", str(private_python))
        assert rc == 0, err

    def detail(key):
        return store.result(owner, service.queue.get(owner, key)["engine_job"])

    def as_legacy_receipt(key):
        # Prior release journaled the first accepted child in two legacy fields.
        # Re-seal that exact representation with this disposable fixture's key.
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM

        job = service.queue.get(owner, key)["engine_job"]
        with store.db() as db:
            policy, body = db.execute(
                "SELECT policy,body FROM rust_agent_chat_v1 WHERE owner=%s AND job=%s",
                (owner, job),
            ).fetchone()
            aad = json.dumps(
                ["company-agent-rust-chat", 1, owner, job, subject, policy],
                ensure_ascii=False,
                separators=(",", ":"),
            ).encode()
            key = AESGCM((store.directory / "checkpoint.key").read_bytes())
            state = json.loads(key.decrypt(bytes(body[:12]), bytes(body[12:]), aad))
            j = state["roles"]
            (done,) = j.pop("completed")
            j.pop("profiles", None)
            j.pop("profile_order", None)
            assert not j.pop("routes") and j.pop("mode") == "delegated"
            j.update(receipt=done["receipt"], report=done["report"])
            iv = os.urandom(12)
            updated = iv + key.encrypt(
                iv,
                json.dumps(state, ensure_ascii=False, separators=(",", ":")).encode(),
                aad,
            )
            db.execute(
                "UPDATE rust_agent_chat_v1 SET body=%s WHERE owner=%s AND job=%s",
                (updated, owner, job),
            )

    def normalized(turns):
        value = re.sub(
            r"call_[a-f0-9]{32}_",
            "call_JOB_",
            json.dumps(turns, sort_keys=True, ensure_ascii=False),
        )
        return hashlib.sha256(value.encode()).hexdigest()

    async def sample(arm, route=None, provider=None):
        turns = path if route is None else route
        expected_roles = ["coordinator"]
        for tool, _ in turns:
            if tool.startswith("delegate_"):
                expected_roles.extend([tool.removeprefix("delegate_"), "coordinator"])
        key = add()
        start = len(calls)
        delegated.extend(turns)
        if arm == "rust":
            await native()
        else:
            with workflow.bind():
                runner = original if provider is None else provider
                await runner._run_claimed(runner.queue.claim())
        value = detail(key)
        assert (
            value["status"] == "done"
            and start + len(turns) == len(calls)
            and not delegated
        ), (key, value)
        assert value["framework"] == ("rust" if arm == "rust" else "langgraph")
        assert value["model_steps"] == len(turns) and value["usage"] == {
            "input_tokens": 10 * len(turns),
            "output_tokens": 5 * len(turns),
        }
        assert value["agent_visits"] == expected_roles
        assert [d["agent"] for d in value["delegations"]] == expected_roles[1::2]
        assert all(d["status"] == "completed" for d in value["delegations"])
        return key, normalized(calls[start:]), value

    async def compare(turns=None, provider=None):
        _, request_hash, baseline = await sample("python", turns, provider)
        _, observed, new = await sample("rust", turns, provider)
        assert observed == request_hash
        # Compare every stable public field. Per-job and timing identifiers are indeterminate.
        for value in (baseline, new):
            value.pop("job_id")
            value.pop("framework")
            for c in value["model_calls"]:
                c.pop("latency_seconds")
            for d in value["delegations"]:
                d.pop("id")
        assert new == baseline, {
            k: (v, new.get(k)) for k, v in baseline.items() if new.get(k) != v
        }
        return request_hash

    try:
        request_hash = await compare()
        # Every supported registered role and a repeated role, multiple independent receipts,
        # explicit role routing/options, and a coordinator that differs from the default.
        routes = {
            "data": {
                "model": "fixture-data",
                "reasoning_effort": "low",
                "max_tokens": 1024,
            },
            "coordinator": {
                "model": "fixture-coordinator",
                "max_tokens": 2048,
                "request_timeout_seconds": 25,
            },
        }
        config.write_text(json.dumps({**cfg, "role_models": routes}))
        routed = create_service()
        sequence = []
        for role in (
            "data",
            "research",
            "document",
            "engineering",
            "eip",
            "reviewer",
            "knowledge",
            "data",
        ):
            sequence.extend(
                [
                    (
                        "delegate_" + role,
                        {"task": "彙整本次文字。", "context": "僅使用本次提供的資料。"},
                    ),
                    finish_child,
                ]
            )
        await compare([*sequence, finish], routed)
        assert (
            calls[-1]["model"] == "fixture-coordinator"
            and calls[-2]["model"] == "fixture-data"
        )
        assert (
            calls[-2]["reasoning_effort"] == "low"
            and calls[-2]["max_completion_tokens"] == 1024
        )
        config.write_text(json.dumps(cfg))
        # Hybrid has a wider, ordered coordinator tool catalog. The model may select a
        # coordinator read, which must move to the original owner-bound tool exactly once.
        hybrid_cfg = {
            **cfg,
            "orchestration_mode": "hybrid",
            "role_models": {
                "coordinator": {"model": "gemini-fixture"},
                "reviewer": {"model": "gemini-fixture"},
            },
        }
        config.write_text(json.dumps(hybrid_cfg))
        await compare(
            [
                ("delegate_reviewer", {"task": "整理文字。"}),
                finish_child,
                specialist,
                finish_child,
                finish,
            ],
            create_service(),
        )
        assert "__thought__" in calls[-1]["messages"][2]["tool_calls"][0]["id"]
        assert (
            calls[-1]["messages"][3]["tool_call_id"]
            == calls[-1]["messages"][2]["tool_calls"][0]["id"]
        )
        key = add()
        start = len(calls)
        delegated.extend(
            [
                specialist,
                finish_child,
                ("search_files", {"root": "uploads", "query": "此內容不存在"}),
            ]
        )
        await native()
        assert (
            len(calls) == start + 3
            and service.queue.public(owner, key)["status"] == "queued"
        )
        delegated.append(finish)
        await mixed()
        assert (
            len(calls) == start + 4
            and detail(key)["status"] == "done"
            and detail(key)["orchestration_mode"] == "hybrid"
        )
        assert "__thought__" in calls[-1]["messages"][-2]["tool_calls"][0]["id"]
        config.write_text(json.dumps(cfg))
        # Actual repository production routing/parameters/catalog order with only the
        # already-authenticated loopback gateway and a disposable state directory.
        production = json.loads(
            (
                Path(__file__).resolve().parents[4]
                / "company_agent/configs/config.production.json"
            ).read_text()
        )
        production["state_dir"] = cfg["state_dir"]
        config.write_text(json.dumps(production, ensure_ascii=False))
        oracle = create_service()
        await compare(
            [
                specialist,
                finish_child,
                ("delegate_research", {"task": "整理文字。"}),
                finish_child,
                finish,
            ],
            oracle,
        )
        configured = production["role_models"]
        assert calls[-5]["model"] == configured["coordinator"]["model"]
        assert calls[-4]["model"] == configured["knowledge"]["model"]
        catalog = calls[-4]["messages"][0]["content"]
        assert (
            catalog.index('"name": "lite"')
            < catalog.index('"name": "flash"')
            < catalog.index('"name": "pro"')
        )
        assert '"name": "lite"' not in calls[-2]["messages"][0]["content"]
        key = add()
        start = len(calls)
        delegated.extend(
            [specialist, ("search_files", {"root": "uploads", "query": "僅測試"})]
        )
        await native()
        assert (
            len(calls) == start + 2
            and service.queue.public(owner, key)["status"] == "queued"
        )
        delegated.extend([finish_child, finish])
        await mixed()
        assert len(calls) == start + 4 and detail(key)["status"] == "done"
        key = add()
        start = len(calls)
        delegated.extend(
            [specialist, ("search_files", {"root": "uploads", "query": "僅測試"})]
        )
        await native()
        production["model_profiles"] = dict(
            reversed(list(production["model_profiles"].items()))
        )
        config.write_text(json.dumps(production, ensure_ascii=False))
        await mixed()
        assert (
            len(calls) == start + 2
            and service.queue.public(owner, key)["status"] == "error"
        )
        config.write_text(json.dumps(cfg))
        # A single long user message is retained whole by the original summary cutoff.
        with workflow.bind():
            long = submit(owner, subject, "ISO9001 " + ("原文" * 1400))
        start = len(calls)
        delegated.append(finish)
        await native()
        assert len(calls) == start + 1 and detail(long)["status"] == "done"
        key = add()
        offset = len(calls)

        def interrupt_child():
            fail_next()
            return specialist[1]

        delegated.append((specialist[0], interrupt_child))
        await native()
        assert (
            service.queue.public(owner, key)["status"] == "error"
            and len(calls) == offset + 2
        )
        initial = service.queue.get(owner, key)["engine_job"]
        service.queue.resume(owner, subject, key)
        delegated.extend([finish_child, finish])
        await native()
        assert (
            len(calls) == offset + 4
            and detail(key)["job_id"] == initial
            and detail(key)["model_steps"] == 4
        )

        legacy_key = add()

        def interrupt_final():
            fail_next()
            return args

        start = len(calls)
        delegated.extend([specialist, ("complete_assignment", interrupt_final)])
        await native()
        assert (
            len(calls) == start + 3
            and service.queue.public(owner, legacy_key)["status"] == "error"
        )
        as_legacy_receipt(legacy_key)
        service.queue.resume(owner, subject, legacy_key)
        delegated.append(finish)
        await native()
        assert len(calls) == start + 4 and detail(legacy_key)["status"] == "done"
        assert len(detail(legacy_key)["delegations"]) == 1
        # Store the largest supported gateway bodies once. Switch at the last
        # durable tools boundary before purchasing a reply that could exceed the journal.
        with workflow.bind():
            large = submit(owner, subject, "大型模型回應移交")
        start = len(calls)
        delegated.append(specialist)
        await native()
        assert (
            len(calls) == start + 1
            and service.queue.public(owner, large)["status"] == "queued"
        )
        delegated.extend([finish_child, finish])
        await mixed()
        assert len(calls) == start + 3 and detail(large)["status"] == "done"
        fallback = ("validate_delivery", {})
        for mode, paid, remaining in [
            ("root", [fallback], [finish]),
            (
                "child",
                [
                    specialist,
                    ("search_files", {"root": "uploads", "query": "本次不存在的內容"}),
                ],
                [finish_child, finish],
            ),
            (
                "after_return",
                [specialist, finish_child, fallback],
                [finish],
            ),
            (
                "later_child",
                [
                    specialist,
                    finish_child,
                    ("delegate_reviewer", {"task": "核對文字。"}),
                    ("inspect_artifact", {"artifact_id": "missing-owned-output"}),
                ],
                [finish_child, finish],
            ),
        ]:
            key = add()
            start = len(calls)
            delegated.extend(paid)
            await native()
            assert (
                service.queue.get(owner, key)["status"] == "queued"
                and len(calls) == start + len(paid)
                and not delegated
            ), mode
            if mode == "after_return":
                as_legacy_receipt(key)
            await native()
            assert len(calls) == start + len(paid)
            delegated.extend(remaining)
            await mixed()
            value = detail(key)
            assert (
                not delegated
                and value["status"] == "done"
                and value["framework"] == "langgraph"
            ), (mode, value)
            assert (
                len(calls) - start == value["model_steps"] == len(paid) + len(remaining)
            )
            assert len(value["model_calls"]) == value["model_steps"] and [
                c["step"] for c in value["model_calls"]
            ] == list(range(1, value["model_steps"] + 1))
        # Authenticated role routing also survives a handoff inside a later paid specialist.
        config.write_text(json.dumps({**cfg, "role_models": routes}))
        key = add()
        start = len(calls)
        delegated.extend(
            [
                specialist,
                finish_child,
                ("delegate_data", {"task": "核對文字。"}),
                ("inspect_artifact", {"artifact_id": "missing-owned-output"}),
            ]
        )
        await native()
        assert (
            len(calls) == start + 4
            and service.queue.get(owner, key)["status"] == "queued"
        )
        delegated.extend([finish_child, finish])
        await mixed()
        assert len(calls) == start + 6 and detail(key)["status"] == "done"
        assert [c["model"] for c in calls[start:]] == [
            "fixture-coordinator",
            "fixture-worker",
            "fixture-coordinator",
            "fixture-data",
            "fixture-data",
            "fixture-coordinator",
        ]
        config.write_text(json.dumps(cfg))
        # An operator changing a role's model after native has paid must not silently
        # route the existing continuation or bill the newly configured provider.
        config.write_text(json.dumps({**cfg, "role_models": routes}))
        key = add()
        start = len(calls)
        delegated.append(fallback)
        await native()
        assert len(calls) == start + 1
        config.write_text(
            json.dumps({**cfg, "role_models": {**routes, "data": {"model": "changed"}}})
        )
        await mixed()
        assert (
            len(calls) == start + 1
            and service.queue.public(owner, key)["status"] == "error"
        )
        config.write_text(json.dumps(cfg))
        # Direct mixed mode must switch under its own lease, without restarting the worker.
        key = add()
        start = len(calls)
        delegated.extend([fallback, finish])
        await mixed()
        assert (
            detail(key)["status"] == "done"
            and len(calls) == start + 2
            and not delegated
        )
        # Tampering with an ambiguous paid continuation must never trigger another HTTP call.
        key = add()
        start = len(calls)
        delegated.append(fallback)
        await native()
        job = service.queue.get(owner, key)["engine_job"]
        with store.db() as db:
            db.execute(
                "UPDATE rust_agent_chat_v1 SET body=set_byte(body,20,get_byte(body,20) # 1) WHERE owner=%s AND job=%s",
                (owner, job),
            )
        await mixed()
        assert (
            service.queue.public(owner, key)["status"] == "error"
            and len(calls) == start + 1
        )

        if benchmark:
            with store.db() as db:
                db.execute(
                    "CREATE TABLE role_benchmark_times(id text primary key, ms double precision)"
                )
                db.execute("""CREATE FUNCTION role_timing() RETURNS trigger LANGUAGE plpgsql SET search_path FROM CURRENT AS $$ BEGIN
                    IF OLD.status='running' AND NEW.status='done' THEN INSERT INTO role_benchmark_times VALUES(NEW.id,(extract(epoch FROM clock_timestamp())-NEW.started)*1000); END IF;
                    RETURN NEW; END $$""")
                db.execute(
                    "CREATE TRIGGER role_job_time AFTER UPDATE OF status ON web_jobs FOR EACH ROW EXECUTE FUNCTION role_timing()"
                )
            report = []
            for delay in [0, 250, 1000]:
                set_delay(delay)
                runs = 20
                schedule = ["python", "rust"] * runs
                random.Random(19027 + delay).shuffle(schedule)
                samples = {"python": [], "rust": []}
                for i, arm in enumerate(["python", "rust"] * 2 + schedule):
                    key, wire, _ = await sample(arm)
                    assert wire == request_hash
                    with store.db() as db:
                        ms = db.execute(
                            "SELECT ms FROM role_benchmark_times WHERE id=%s", (key,)
                        ).fetchone()[0]
                    if i >= 4:
                        samples[arm].append(round(ms, 3))
                report.append(
                    {
                        "delay_per_model_call_ms": delay,
                        "runs_per_arm": runs,
                        "samples_ms": samples,
                        "stats": {
                            k: {
                                "p50_ms": round(statistics.median(v), 3),
                                "p95_ms": sorted(v)[math.ceil(0.95 * len(v)) - 1],
                            }
                            for k, v in samples.items()
                        },
                    }
                )
            Path(benchmark).write_text(
                json.dumps(
                    {
                        "scenario": "coordinator → knowledge → coordinator with mandatory typed tool responses; no attachments, external grants or artifact",
                        "scope": "PostgreSQL claim-started to terminal web_jobs update, excludes startup, queue wait and chat delivery; isolated fixture in shared developer host",
                        "original": "resident Python v31 graph and its encrypted LangGraph checkpoints",
                        "rust": "release Rust worker process per sample; graph time starts after startup; owner-bound AES-GCM role journal and same v6 budgets",
                        "http_calls_per_job": 3,
                        "usage_per_job": {"input_tokens": 30, "output_tokens": 15},
                        "normalized_all_requests_sha256": request_hash,
                        "normalization": "canonical JSON with only the per-job UUID in server-generated tool call IDs replaced",
                        "sample_order": "2 warmups per arm per delay then centrally seeded randomized interleaving",
                        "build": os.environ.get("WORKER_BENCH_BUILD"),
                        "worker_sha256": hashlib.sha256(
                            Path(sys.argv[1]).read_bytes()
                        ).hexdigest(),
                        "python": sys.version.split()[0],
                        "results": report,
                    },
                    ensure_ascii=False,
                    indent=2,
                )
                + "\n"
            )
    finally:
        config.write_text(raw)
        set_delay(0)
