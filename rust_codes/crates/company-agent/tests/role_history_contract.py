"""Exercise verified same-room text roots and chat history on the normal role worker."""

import json
import re
import uuid


async def role_history(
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
):
    from company_agent.api.service import create_service

    raw = config.read_text()
    config.write_text(
        json.dumps(
            {
                **json.loads(raw),
                "orchestration_mode": "delegated",
                "summary_trigger_tokens": 2048,
            }
        )
    )
    oracle = create_service()
    queue = service.queue
    room = str(uuid.uuid4())
    references = []

    def enqueue(text, history=(), refs=()):
        with workflow.bind():
            return queue.submit(
                owner,
                subject,
                room,
                str(uuid.uuid4()),
                text,
                [],
                references=refs,
                conversation=history,
            )

    async def run(arm):
        if arm == "original":
            with workflow.bind():
                await oracle._run_claimed(oracle.queue.claim())
        else:
            opts = (
                ("--native-only", "--python", "/missing-no-python")
                if arm == "native"
                else ("--python", str(private_python))
            )
            rc, out, err = await worker(*opts)
            assert rc == 0, (out[-600:], err[-1600:])

    def complete(text):
        return {"outcome": "completed", "summary": text, "artifact_ids": []}

    def normalized(frames):
        return re.sub(
            r"call_[0-9a-f]{32}_",
            "call_JOB_",
            json.dumps(frames, ensure_ascii=False, sort_keys=True),
        )

    try:
        for value in ("第一件既有回答", "第二件既有回答"):
            key = enqueue("早先的會議問題 " + value)
            delegated.append(("complete_job", complete(value)))
            await run("original")
            assert queue.public(owner, key)["answer"] == value
            references.append(key)

        short = [
            {"id": str(uuid.uuid4()), "role": role, "content": content}
            for role, content in [
                ("user", "上次先確認時間。"),
                ("assistant", "會議約九點。"),
            ]
        ]
        long = [
            {"id": str(uuid.uuid4()), "role": role, "content": value * 400}
            for role, value in [
                ("user", "較早時程"),
                ("assistant", "舊有說明"),
                ("user", "討論修正"),
                ("assistant", "會議結論"),
            ]
        ]
        first = ("delegate_knowledge", {"task": "整理會議內容。"})
        finish_child = ("complete_assignment", complete("先確定時間。"))
        finish = ("complete_job", complete("九點開會。"))
        look = ("search_files", {"root": "history_1", "query": "只取前輪確認過的內容"})
        for label, history, cold in [
            ("short", short, False),
            ("summarized", long, False),
            ("cold", short, True),
            ("summarized-cold", long, True),
        ]:
            expected = None
            for arm in ("original", "native"):
                key = enqueue("依前文確認會議。", history, references)
                offset = len(calls)
                delegated.extend(
                    [first, look, finish_child, finish]
                    if cold
                    else [first, finish_child, finish]
                )
                await run(arm)
                if arm == "native" and cold:
                    assert (
                        queue.public(owner, key)["status"] == "queued"
                        and len(delegated) == 2
                    )
                    paid = len(calls)
                    await run("native")
                    assert len(calls) == paid
                    await run("mixed")
                value = queue.store.result(owner, queue.get(owner, key)["engine_job"])
                assert not delegated and value["status"] == "done", (label, value)
                frames = calls[offset:]
                assert (
                    len(frames)
                    == value["model_steps"]
                    == 3 + int(cold) + int(history is long)
                )
                assert value["framework"] == (
                    "rust" if arm == "native" and not cold else "langgraph"
                )
                assert value["usage"] == {
                    "input_tokens": 10 * (3 + int(cold)) + 60 * int(history is long),
                    "output_tokens": 5 * (3 + int(cold)) + 6 * int(history is long),
                }
                root, child = [f for f in frames if f.get("tools")][:2]
                for f in (root, child):
                    header = f["messages"][0]["content"]
                    assert (
                        '可用根目錄：[{"name": "uploads", "can_publish": false}, {"name": "history_1", "can_publish": false}, {"name": "history_2", "can_publish": false}]'
                        in header
                    )
                data = json.loads(
                    root["messages"][-1]["content"].split("操作授權）：\n")[-1]
                )
                assert [
                    v["job"] for v in data["previous_results"]
                ] == references and list(data) == [
                    "uploads",
                    "history_1",
                    "previous_results",
                    "history_2",
                ]
                assert [v["answer"] for v in data["previous_results"]] == [
                    "第一件既有回答",
                    "第二件既有回答",
                ]
                if expected:
                    assert normalized(frames) == normalized(expected), (
                        label,
                        [
                            i
                            for i, (a, b) in enumerate(zip(frames, expected))
                            if normalized(a) != normalized(b)
                        ],
                    )
                expected = frames
        key = enqueue("摘要後恢復這項委派。", long, references)
        offset = len(calls)
        fail_after_compaction()
        delegated.append(finish)
        await run("native")
        assert (
            queue.public(owner, key)["status"] == "error" and len(calls) == offset + 2
        )
        queue.resume(owner, subject, key)
        await run("native")
        job = queue.get(owner, key)["engine_job"]
        result = queue.store.result(owner, job)
        assert (
            result["status"] == "done"
            and result["model_steps"] == 3
            and len(calls) == offset + 3
        )
        assert result["usage"] == {"input_tokens": 70, "output_tokens": 11}
        assert sum(not r.get("tools") for r in calls[offset:]) == 1
        with queue.store.db() as db:
            assert db.execute(
                "SELECT count(*) FROM tool_receipts WHERE owner=%s AND job=%s AND name='compact_conversation'",
                (owner, job),
            ).fetchone() == (1,)
        # A paid handoff must re-check the previous result before opening any child tool.
        key = enqueue("再次查看前文。", short, references)
        offset = len(calls)
        delegated.append(("validate_delivery", {}))
        await run("native")
        assert (
            queue.public(owner, key)["status"] == "queued" and len(calls) == offset + 1
        )
        source = queue.get(owner, references[0])["engine_job"]
        with queue.store.db() as db:
            db.execute(
                "UPDATE jobs SET result=(result::jsonb || %s::jsonb)::text WHERE owner=%s AND id=%s",
                (json.dumps({"answer": "changed"}), owner, source),
            )
        await run("mixed")
        assert (
            queue.public(owner, key)["status"] == "error" and len(calls) == offset + 1
        )
    finally:
        config.write_text(raw)
