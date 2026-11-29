"""Execute real Rust and v31 parallel jobs against one disposable PostgreSQL and model."""

import asyncio
import json
import os
import re
import sys
from copy import deepcopy

import aiohttp.web


async def parallel_roles(
    config, workflow, service, submit, worker, private_python, owner, subject, upstream
):
    from company_agent.api.service import create_service

    raw = config.read_text()
    cfg = json.loads(raw)
    cfg.update(
        orchestration_mode="delegated",
        role_models={"coordinator": {"model": "gemini-fixture"}},
    )
    config.write_text(json.dumps(cfg))
    oracle = create_service()
    store = service.queue.store
    wanted = ["knowledge", "data", "knowledge"]
    key = None
    scenario = None
    seen = []
    active = peak = 0
    arrived = set()
    all_arrived = asyncio.Event()
    fail_once = False

    def enqueue():
        with workflow.bind():
            return submit(owner, subject, "彙整甲乙丙三份純文字觀點。")

    def result():
        return store.result(owner, service.queue.get(owner, key)["engine_job"])

    def sql(query, params=()):
        with store.db() as db:
            return db.execute(query, params).fetchall()

    async def handler(request, data):
        nonlocal active, peak, fail_once
        name = scenario
        role = re.search(r"本次角色 ID：([a-z]+)", data["messages"][0]["content"])[1]
        history = data["messages"][1:]
        typed = {
            "outcome": "completed",
            "summary": "整合本次觀點。",
            "artifact_ids": [],
        }
        task = None
        if role == "coordinator":
            if not any(m["role"] == "tool" for m in history):
                reply = [
                    (
                        "delegate_" + r,
                        {
                            "task": f"task-{i}",
                            "context": "只用這項文字。",
                            "work_key": f"scope-{i}",
                        },
                    )
                    for i, r in enumerate(wanted)
                ]
                if scenario == "dependency":
                    reply[-1][1]["requires_evidence"] = ["unregistered-id"]
                if scenario == "budget":
                    job = service.queue.get(owner, key)["engine_job"]
                    sql(
                        "UPDATE job_budgets SET step_limit=2 WHERE owner=%s AND job=%s RETURNING step_limit",
                        (owner, job),
                    )
            elif scenario == "later" and sum(
                m["role"] == "tool" for m in history
            ) == len(wanted):
                reply = [("validate_delivery", {})]
            elif name in {"resolve", "unresolved"}:
                receipts = [
                    json.loads(m["content"])
                    for m in history
                    if m["role"] == "tool" and m["content"].startswith("{")
                ]
                prior = [
                    r["assignment_id"]
                    for r in receipts
                    if r.get("status") != "completed" and "assignment_id" in r
                ]
                if name == "resolve" and len(receipts) == 3:
                    reply = [
                        (
                            "delegate_knowledge",
                            {
                                "task": "task-3",
                                "work_key": "recheck",
                                "resolves_assignments": list(reversed(prior)),
                            },
                        )
                    ]
                elif (
                    name == "unresolved"
                    and len([m for m in history if m["role"] == "tool"]) > 3
                ):
                    reply = [
                        (
                            "complete_job",
                            {
                                **typed,
                                "outcome": "blocked",
                                "blockers": ["仍無原始圖片。"],
                            },
                        )
                    ]
                else:
                    reply = [("complete_job", typed)]
            else:
                reply = [("complete_job", typed)]
        else:
            task = int(json.loads(history[0]["content"])["task"].split("-")[1])
            active += 1
            peak = max(peak, active)
            try:
                if not any(m["role"] == "tool" for m in history) and task < len(wanted):
                    arrived.add(task)
                    if len(arrived) == len(wanted):
                        all_arrived.set()
                    if (
                        name in {"ok", "handoff", "later", "retry", "cancel", "crash"}
                        and len(seen) < len(wanted) + 1
                    ):
                        await asyncio.wait_for(all_arrived.wait(), 8)
                    await asyncio.sleep([0.075, 0.035, 0][task])
                if name in {"cancel", "crash"} and task != 2:
                    connection = request.transport
                    while connection is not None and not connection.is_closing():
                        await asyncio.sleep(0.02)
                    return aiohttp.web.json_response(
                        {"error": {"message": "cancelled"}}, status=503
                    )
                if task == 1 and scenario == "retry" and fail_once:
                    job = service.queue.get(owner, key)["engine_job"]
                    for _ in range(180):
                        if (
                            sql(
                                "SELECT count(*) FROM rust_agent_parallel_v1 WHERE owner=%s AND job=%s AND status='returned'",
                                (owner, job),
                            )[0][0]
                            == 2
                        ):
                            break
                        await asyncio.sleep(0.025)
                    else:
                        raise AssertionError("sibling replies not committed")
                    fail_once = False
                    seen.append((role, task, data))
                    return aiohttp.web.json_response(
                        {"error": {"message": "deliberate failure"}}, status=429
                    )
                if (
                    scenario == "handoff"
                    and task == 0
                    and not any(m["role"] == "tool" for m in history)
                ):
                    reply = [
                        ("search_files", {"root": "uploads", "query": "不存在的字串"})
                    ]
                else:
                    answer = {**typed, "summary": f"觀點 {task}"}
                    if name in {"resolve", "unresolved"} and task in {0, 2}:
                        if task == 0:
                            answer.update(
                                outcome="needs_input",
                                missing_inputs=[" 資料甲 ", "資料乙"],
                            )
                        else:
                            answer.update(
                                outcome="blocked", blockers=["權限丙", "權限丁"]
                            )
                    reply = [("complete_assignment", answer)]
            finally:
                active -= 1
        seen.append((role, task, data))
        calls = [
            {
                "id": f"fixture-{i}__thought__" + "B" * 160,
                "type": "function",
                "function": {"name": t, "arguments": json.dumps(a, ensure_ascii=False)},
            }
            for i, (t, a) in enumerate(reply)
        ]
        return aiohttp.web.json_response(
            {
                "id": "batch-fixture",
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
                            "tool_calls": calls,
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

    def reset(name):
        nonlocal scenario, active, peak, all_arrived, fail_once, key
        scenario = name
        active = peak = 0
        seen.clear()
        arrived.clear()
        all_arrived = asyncio.Event()
        fail_once = name == "retry"
        key = enqueue()

    async def native():
        rc, out, err = await worker("--native-only", "--python", "/missing-no-python")
        assert rc == 0, (out[-300:], err[-2000:])

    async def mixed():
        rc, out, err = await worker("--python", str(private_python))
        assert rc == 0, (out[-300:], err[-2000:])

    def canonical(v):
        return re.sub(
            r"call_[0-9a-f]{32}_",
            "call_JOB_",
            json.dumps(v, ensure_ascii=False, sort_keys=True),
        )

    def wire():
        # PostgreSQL allocates consecutive child steps concurrently. Each child's exact
        # remaining allowance is checked separately from the request keyed by its own task.
        bodies = {}
        credits = []
        for idx, (r, t, d) in enumerate(seen):
            value = canonical(d)
            if t is not None:
                credits.append(int(re.search(r"本工作剩餘模型呼叫 (\d+) 次", value)[1]))
                value = re.sub(
                    r"本工作剩餘模型呼叫 \d+ 次", "本工作剩餘模型呼叫 STEP 次", value
                )
            bodies[str(t) if t is not None else ("first" if idx == 0 else "last")] = (
                value
            )
        assert sorted(credits) == [37, 38, 39], credits
        return bodies

    def public():
        r = deepcopy(result())
        assert (
            r["status"] == "done"
            and r["model_steps"] == 5
            and len(r["model_calls"]) == 5
        ), r
        assert r["budget"]["used"] == 5 and r["usage"] == {
            "input_tokens": 50,
            "output_tokens": 25,
        }
        assert [d["agent"] for d in r["delegations"]] == wanted
        ids = [d["id"] for d in r["delegations"]]
        assert [s.split("_")[-1] for s in ids] == ["0", "1", "2"]
        final = seen[-1][2]["messages"]
        assert [
            json.loads(m["content"])["assignment_id"]
            for m in final
            if m["role"] == "tool"
        ] == ids
        assert [m["tool_call_id"] for m in final if m["role"] == "tool"] == [
            id + "__thought__" + "B" * 160 for id in ids
        ]
        assert r["agent_visits"] == [c["agent"] for c in r["model_calls"]]
        for c in r["model_calls"]:
            c.pop("latency_seconds")
        assert [c.pop("step") for c in r["model_calls"]] == [1, 2, 3, 4, 5]
        r["model_calls"][1:4] = sorted(r["model_calls"][1:4], key=lambda c: c["agent"])
        r["agent_visits"][1:4] = sorted(r["agent_visits"][1:4])
        r.pop("framework")
        r.pop("job_id")
        return canonical(r)

    upstream.append(handler)
    try:
        reset("ok")
        with workflow.bind():
            await oracle._run_claimed(oracle.queue.claim())
        assert peak == 3 and result()["framework"] == "langgraph", result()
        expected_wire, expected_result = wire(), public()
        reset("ok")
        await native()
        assert peak == 3 and result()["framework"] == "rust"
        assert public() == expected_result
        assert wire() == expected_wire, [
            k for k, v in wire().items() if expected_wire[k] != v
        ]
        for name, prefix, total in [("handoff", 4, 6), ("later", 5, 6)]:
            reset(name)
            await native()
            assert (
                len(seen) == prefix
                and service.queue.public(owner, key)["status"] == "queued"
            ), (name, len(seen), service.queue.public(owner, key))
            await native()
            assert len(seen) == prefix
            await mixed()
            r = result()
            assert (
                len(seen) == total == r["model_steps"]
                and r["status"] == "done"
                and r["framework"] == "langgraph"
            ), (name, r, len(seen))
            assert [d["agent"] for d in r["delegations"]] == wanted
            audit = sql(
                "SELECT count(*) FROM audit WHERE owner=%s AND job=%s AND action='complete_assignment'",
                (owner, r["job_id"]),
            )
            assert audit[0][0] == len(r["delegations"])
        reference = None
        for arm in ["v31", "native"]:
            reset("resolve")
            if arm == "v31":
                with workflow.bind():
                    await oracle._run_claimed(oracle.queue.claim())
            else:
                await native()
            r = result()
            assert r["status"] == "done" and r["model_steps"] == 7 and len(seen) == 7, (
                r,
                seen,
            )
            reports = r["delegations"]
            assert [c["status"] for c in reports] == [
                "needs_input",
                "completed",
                "blocked",
                "completed",
            ]
            assert reports[-1]["resolves_assignments"] == [
                reports[2]["id"],
                reports[0]["id"],
            ]
            assert [c["work_key"] for c in reports] == [
                "scope-0",
                "scope-1",
                "scope-2",
                "recheck",
            ]
            audit = sql(
                "SELECT status,count(*) FROM audit WHERE owner=%s AND job=%s AND action='complete_assignment' GROUP BY status",
                (owner, r["job_id"]),
            )
            assert dict(audit) == {"completed": 2, "blocked": 1, "needs_input": 1}
            tail = canonical([s[2] for s in seen[-3:]])
            if reference:
                assert tail == reference
            reference = tail
        reset("unresolved")
        await native()
        assert len(seen) == 5 and service.queue.public(owner, key)["status"] == "queued"
        await mixed()
        assert result()["status"] == "blocked" and len(seen) == 6
        reset("retry")
        await native()
        assert len(seen) == 4 and service.queue.public(owner, key)["status"] == "error"
        job = service.queue.get(owner, key)["engine_job"]
        rows = sql(
            "SELECT ordinal,status,body FROM rust_agent_parallel_v1 WHERE job=%s AND owner=%s ORDER BY ordinal",
            (job, owner),
        )
        assert [r[1] for r in rows] == ["returned", "failed", "returned"]
        assert all("觀點".encode() not in bytes(r[2]) for r in rows if r[2] is not None)
        for ordinal, _, body in (rows[0], rows[2]):
            sql(
                "UPDATE rust_agent_parallel_v1 SET body=%s WHERE owner=%s AND job=%s AND ordinal=%s RETURNING ordinal",
                (body, owner, job, 2 - ordinal),
            )
        service.queue.resume(owner, subject, key)
        await native()
        assert (
            len(seen) == 4
            and service.queue.public(owner, key)["status"] == "error"
            and store.attempts(job) == 4
        )
        for ordinal, _, body in (rows[0], rows[2]):
            sql(
                "UPDATE rust_agent_parallel_v1 SET body=%s WHERE owner=%s AND job=%s AND ordinal=%s RETURNING ordinal",
                (body, owner, job, ordinal),
            )
        service.queue.resume(owner, subject, key)
        await native()
        assert (
            len(seen) == 6
            and result()["model_steps"] == 6
            and result()["status"] == "done"
        )
        assert sum(t == 0 for _, t, _ in seen) == sum(t == 2 for _, t, _ in seen) == 1
        assert sum(t == 1 for _, t, _ in seen) == 2
        for name in ["dependency", "budget"]:
            reset(name)
            await native()
            assert (
                len(seen) == 1
                and service.queue.public(owner, key)["status"] == "queued"
            )
            assert service.queue.request_cancel(owner, key)
        reset("cancel")
        waiting = asyncio.create_task(native())
        await asyncio.wait_for(all_arrived.wait(), 15)
        assert service.queue.request_cancel(owner, key)
        await waiting
        assert service.queue.public(owner, key)["status"] == "cancelled"

        async def wait_disconnected():
            for _ in range(160):
                if not active:
                    return
                await asyncio.sleep(0.025)
            raise AssertionError("upstream still executing after worker stopped")

        await wait_disconnected()
        reset("crash")
        process = await asyncio.create_subprocess_exec(
            sys.argv[1],
            "--native-only",
            "--python",
            "/missing-no-python",
            stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL,
        )
        try:
            await asyncio.wait_for(all_arrived.wait(), 15)
            job = service.queue.get(owner, key)["engine_job"]
            for _ in range(200):
                if (
                    sql(
                        "SELECT count(*) FROM rust_agent_parallel_v1 WHERE owner=%s AND job=%s AND status='returned'",
                        (owner, job),
                    )[0][0]
                    == 1
                ):
                    break
                await asyncio.sleep(0.025)
            else:
                raise AssertionError("confirmed child not saved before crash")
        finally:
            process.kill()
            await process.wait()
        await wait_disconnected()
        used = store.attempts(job)
        await native()
        assert (
            service.queue.public(owner, key)["status"] == "interrupted"
            and store.attempts(job) == used == 4
        )
        service.queue.resume(owner, subject, key)
        scenario = "recover"
        await native()
        assert result()["status"] == "done" and result()["model_steps"] == 7
        assert sum(t == 2 for _, t, _ in seen) == 1

        reset("capacity")
        old_slots = os.environ.get("MODEL_MAX_CONCURRENT_REQUESTS")
        os.environ["MODEL_MAX_CONCURRENT_REQUESTS"] = "1"
        try:
            await native()
            assert peak == 1 and len(seen) == 5 and result()["status"] == "done", (
                peak,
                len(seen),
                service.queue.public(owner, key),
            )
        finally:
            if old_slots is None:
                os.environ.pop("MODEL_MAX_CONCURRENT_REQUESTS")
            else:
                os.environ["MODEL_MAX_CONCURRENT_REQUESTS"] = old_slots
    finally:
        upstream.clear()
        config.write_text(raw)
