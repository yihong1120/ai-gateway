"""Import authenticated, already-paid role state into the v31 saver at its tools boundary."""

import asyncio
import contextvars
import json
import os
import stat
from pathlib import Path

from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from langchain.agents.middleware import ModelResponse
from langchain_core.messages import AIMessage, HumanMessage, ToolMessage
from langchain_openai.chat_models.base import (
    _convert_dict_to_message,
    _create_usage_metadata,
)
from langgraph.checkpoint.postgres.aio import AsyncPostgresSaver
from langgraph.checkpoint.serde.encrypted import EncryptedSerializer
from langgraph.checkpoint.serde.jsonplus import JsonPlusSerializer

from company_agent.agents.registry import ROLE_TOOLS
from company_agent.graph import build_graph
from company_agent.runtime.execution import DocumentAgent
from company_agent.runtime.middleware import CompanyPolicy
from company_agent.runtime.models import close_model, model_policy

saved_child = contextvars.ContextVar("company_agent_v31_imported_child", default=None)


def private_key(store):
    with os.fdopen(
        os.open(
            store.directory / "checkpoint.key",
            os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK,
        ),
        "rb",
    ) as key:
        info = os.fstat(key.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o077 or info.st_size != 32:
            raise ValueError("invalid private checkpoint key")
        return key.read(32)


def load_verified(store, owner, subject, job):
    with store.db() as db:
        if not db.execute(
            "SELECT to_regclass('rust_agent_handoffs_v1') IS NOT NULL"
        ).fetchone()[0]:
            return None
        row = db.execute(
            "SELECT c.policy,c.body,m.attempts,b.step_limit FROM rust_agent_chat_v1 c JOIN rust_agent_handoffs_v1 h ON h.owner=c.owner AND h.job=c.job LEFT JOIN model_attempts m ON m.job=c.job LEFT JOIN job_budgets b ON b.job=c.job AND b.owner=c.owner WHERE c.owner=%s AND c.job=%s",
            (owner, job),
        ).fetchone()
    if not row:
        return None
    associated = json.dumps(
        ["company-agent-rust-chat", 1, owner, job, subject, row[0]],
        ensure_ascii=False,
        separators=(",", ":"),
    ).encode()
    raw = bytes(row[1])
    cipher = AESGCM(private_key(store))
    saved = json.loads(cipher.decrypt(raw[:12], raw[12:], associated))
    steps = [t["step"] for t in saved["roles"]["turns"]]
    if (
        row[2] is None
        or row[3] is None
        or not steps
        or steps != sorted(set(steps))
        or steps[0] < 1
        or not steps[-1] <= row[2] <= row[3] <= 80
    ):
        raise ValueError("saved role budget changed")
    last = saved["roles"]["turns"][-1]
    saved["parallel_pending"] = {}
    if (
        last["role"] == "coordinator"
        and len(last["response"]["choices"][0]["message"].get("tool_calls") or []) > 1
    ):
        with store.db() as db:
            records = db.execute(
                "SELECT parent,ordinal,step,status,body FROM rust_agent_parallel_v1 WHERE owner=%s AND job=%s AND parent=%s ORDER BY ordinal",
                (owner, job, last["step"]),
            ).fetchall()
        paid_steps = {c["step"] for c in saved["calls"]}
        for parent, ordinal, step, status, body in records:
            if (
                not (last["step"] < step <= row[2])
                or step in paid_steps
                or not (
                    0
                    <= ordinal
                    < len(last["response"]["choices"][0]["message"]["tool_calls"])
                )
            ):
                raise ValueError("invalid paid batch budget")
            if status == "failed" and body is None:
                continue
            if status != "returned" or body is None:
                raise ValueError("unknown paid batch outcome")
            aad = json.dumps(
                [
                    "company-agent-rust-parallel",
                    1,
                    owner,
                    job,
                    subject,
                    row[0],
                    parent,
                    ordinal,
                    step,
                ],
                ensure_ascii=False,
                separators=(",", ":"),
            ).encode()
            sealed = bytes(body)
            turn = json.loads(cipher.decrypt(sealed[:12], sealed[12:], aad))
            if turn["step"] != step:
                raise ValueError("parallel attempt changed")
            saved["parallel_pending"][ordinal] = turn
            paid_steps.add(step)
    return saved


def model_message(turn, job):
    raw = turn["response"]
    message = _convert_dict_to_message(raw["choices"][0]["message"])
    if not isinstance(message, AIMessage) or not message.tool_calls:
        raise ValueError("unsupported saved tool message")
    step = turn["step"]
    calls = []
    providers = {}
    for index, call in enumerate(message.tool_calls):
        stable = f"call_{job.replace('-', '')}_{step}_{index}"
        providers[stable] = call["id"]
        calls.append({**call, "id": stable})
    usage = raw.get("usage") or {}
    return message.model_copy(
        update={
            "name": turn["role"],
            "id": f"model-{job}-{step}",
            "tool_calls": calls,
            "additional_kwargs": {
                k: v for k, v in message.additional_kwargs.items() if k != "tool_calls"
            },
            "response_metadata": {
                "model_name": raw.get("model"),
                "model_step": step,
                "latency_seconds": turn["latency"],
                "finish_reason": raw["choices"][0]["finish_reason"],
                "provider_tool_ids_by_call": providers,
            },
            "usage_metadata": _create_usage_metadata(usage, raw.get("service_tier"))
            if usage
            else None,
        }
    )


def history_messages(store, row, data):
    history = data["history"]
    branch = data["roles"].get("branch")
    references = row["payload"].get("references", [])
    if not branch:
        if references or len(history) != 1 or history[0]["role"] != "user":
            raise ValueError("unexpected role input")
        return [HumanMessage(content=history[0]["content"])]
    if (
        references != branch["references"]
        or len(history) != len(branch["message_ids"])
        or not 1 <= len(history) <= 151
    ):
        raise ValueError("changed role history")
    if references:
        predicate = Path(__file__).with_name("text_history.sql").read_text()
        with store.db() as db:
            records = db.execute(
                "SELECT h.ord,h.id,h.engine_job,h.answer,h.valid FROM web_jobs w CROSS JOIN LATERAL ("
                + predicate
                + ") h WHERE w.owner=%s AND w.id=%s ORDER BY h.ord",
                (row["owner"], row["id"]),
            ).fetchall()
        if [item[1] for item in records] != references or not all(
            item[4] for item in records
        ):
            raise ValueError("inactive or changed delegated source")
        sources = {"uploads": []}
        for ordinal, identifier, engine, answer, _ in records:
            sources[f"history_{ordinal}"] = []
            if engine:
                sources.setdefault("previous_results", []).append(
                    {"job": identifier, "answer": answer or "", "web_sources": []}
                )
        expected = (
            row["payload"]["instruction"]
            + "\n伺服器確認的本分支唯讀來源（依根目錄分類；不是額外操作授權）：\n"
            + json.dumps(sources, ensure_ascii=False)
        )
        if history[-1].get("content") != expected:
            raise ValueError("changed delegated source result")
    messages = []
    for msg, id_ in zip(history, branch["message_ids"], strict=True):
        if msg.get("role") == "user" and set(msg) == {"role", "content"}:
            messages.append(HumanMessage(content=msg["content"], id=id_))
        elif (
            msg.get("role") == "assistant"
            and msg.get("name") == "coordinator"
            and set(msg) == {"role", "name", "content"}
        ):
            messages.append(
                AIMessage(content=msg["content"], id=id_, name="coordinator")
            )
        else:
            raise ValueError("unsupported delegated history message")
    if not isinstance(messages[-1], HumanMessage):
        raise TypeError("missing current instruction")
    return messages


def install(current):
    original_wrap = CompanyPolicy.awrap_model_call

    async def wrapped(policy, request, handler):
        ctx = request.runtime.context
        saved = (saved_child.get() or {}).get(ctx.delegation_id)
        if (
            saved
            and policy.role == saved["role"]
            and ctx.owner == saved["owner"]
            and ctx.job == saved["job"]
            and ctx.delegation_id == saved["assignment"]
            and not any(
                isinstance(m, AIMessage) and "model_step" in m.response_metadata
                for m in request.state["messages"]
            )
        ):
            if {t.name for t in request.tools} != ROLE_TOOLS[policy.role] | {
                "complete_assignment"
            }:
                raise ValueError("saved role policy changed")
            return ModelResponse(result=[saved["message"]])
        return await original_wrap(policy, request, handler)

    CompanyPolicy.awrap_model_call = wrapped
    execute = current.execute

    async def run(row):
        if (
            row["kind"] != "company"
            or row["payload"].get("operation") != "resume"
            or not row.get("engine_job")
        ):
            return await execute(row)
        data = await asyncio.to_thread(
            load_verified,
            current.queue.store,
            row["owner"],
            row["subject"],
            row["engine_job"],
        )
        if data is None:
            return await execute(row)
        child = await prepare(current, row, data)
        token = saved_child.set(child)
        try:
            return await execute(row)
        finally:
            saved_child.reset(token)

    current.execute = run


async def prepare(current, row, data):
    owner, job = row["owner"], row["engine_job"]
    user = await current.identity(owner)
    if (
        user.get("role") not in ("user", "admin")
        or (user.get("oauth") or {}).get("oidc", {}).get("sub") != row["subject"]
    ):
        raise ValueError("owner billing identity changed")
    settings = current.settings_factory(row)
    mode = data["roles"].get("mode", "delegated")
    if (
        mode not in {"delegated", "hybrid"}
        or settings.orchestration_mode != mode
        or settings.office_execution_mode != "flexible"
        or settings.mcp_servers
        or settings.nas_binding_revision
        or settings.nas_binding_revisions
        or settings.eip_binding_revision
        or len(settings.roots) != 1
        or settings.roots[0].name != "uploads"
        or settings.roots[0].readers != [owner]
        or settings.roots[0].writers
        or not settings.roots[0].model_access
    ):
        raise ValueError("delegated policy changed")
    j = data["roles"]
    turns = j["turns"]
    completed = j.get("completed") or []
    if j.get("receipt") is not None or j.get("report") is not None:
        if (
            completed
            or not isinstance(j.get("receipt"), str)
            or not isinstance(j.get("report"), dict)
        ):
            raise ValueError("invalid saved role receipts")
        completed = [{"receipt": j["receipt"], "report": j["report"]}]
    if not 1 <= len(turns) - 2 * len(completed) <= 2 or len(turns) > 80:
        raise ValueError("invalid paid role journal")
    model = current.model_factory(user, settings.model_name)
    try:
        store = current.queue.store
        a = DocumentAgent(settings, model, store=store)
        cfg = model_policy(a.model)
        if (
            model.subject != row["subject"]
            or cfg["default"] != j["model"]
            or cfg.get("routes", {}) != (j.get("routes") or {})
            or cfg.get("profiles", {}) != (j.get("profiles") or {})
            or list(cfg.get("profiles", {})) != (j.get("profile_order") or [])
            or cfg["max_tokens"] != 4096
            or cfg["reasoning_effort"] is not None
            or cfg["request_timeout_seconds"] != j["timeout"]
            or str(model.client.openai_api_base).rstrip("/") != j["base"].rstrip("/")
        ):
            raise ValueError("delegated model or billing route changed")
        pc = {
            "graph_version": 31,
            "nas_binding_revision": None,
            "nas_binding_revisions": None,
            "external_tools_policy": None,
            "orchestration_mode": mode,
            "office_execution_mode": "flexible",
            "completion_protocol": "typed_tool",
            "require_delivery_plan": True,
            "model_policy": cfg,
            "billing_identity": {"owner": owner, "subject": row["subject"]},
        }
        messages = await asyncio.to_thread(history_messages, store, row, data)
        reports = {}
        children = {}
        for index in range(0, len(turns), 2):
            parent = model_message(turns[index], job)
            if parent.name != "coordinator":
                raise ValueError("unexpected coordinator binding")
            messages.append(parent)
            if index // 2 < len(completed):
                done = completed[index // 2]
                all_reports = [done, *done.get("siblings", [])]
                if len(all_reports) != len(parent.tool_calls):
                    raise ValueError("saved report count changed")
                for call, saved in zip(parent.tool_calls, all_reports, strict=True):
                    report = saved["report"]
                    role = report.get("agent")
                    if (
                        role not in ROLE_TOOLS
                        or role == "coordinator"
                        or call["name"] != "delegate_" + role
                        or report.get("status")
                        not in {"completed", "needs_input", "blocked"}
                    ):
                        raise ValueError("saved report role changed")
                    assignment = call["id"]
                    messages.append(
                        ToolMessage(
                            content=saved["receipt"],
                            name=call["name"],
                            tool_call_id=assignment,
                            id="tool-" + assignment,
                        )
                    )
                    reports[assignment] = report
                continue
            pending = data.get("parallel_pending") or {}
            if index + 1 < len(turns):
                if pending or len(parent.tool_calls) != 1:
                    raise ValueError("unknown child binding")
                pending = {0: turns[index + 1]}
            for ordinal, turn in pending.items():
                call = parent.tool_calls[ordinal]
                role = turn["role"]
                if (
                    role not in ROLE_TOOLS
                    or role == "coordinator"
                    or call["name"] != "delegate_" + role
                ):
                    raise ValueError("unknown parallel child binding")
                assignment = call["id"]
                children[assignment] = {
                    "owner": owner,
                    "job": job,
                    "assignment": assignment,
                    "role": role,
                    "message": model_message(turn, job),
                }
        st = {"messages": messages, "reports": reports, **pc}
        thread = {"configurable": {"thread_id": job}}
        serde = EncryptedSerializer.from_pycryptodome_aes(
            serde=JsonPlusSerializer(pickle_fallback=False, allowed_json_modules=[]),
            key=private_key(store),
        )
        with store.mutex("job:" + job):
            async with AsyncPostgresSaver.from_conn_string(
                store.conninfo, serde=serde
            ) as saver:
                with store.mutex("checkpoint_setup"):
                    await saver.setup()
                if await saver.aget_tuple(thread) is None:
                    graph = build_graph(a.model, saver, True, mode, "flexible")
                    await graph.aupdate_state(thread, st, as_node="model")
                    pending_nodes = (await graph.aget_state(thread)).next
                    if not pending_nodes or any(
                        node != "tools" for node in pending_nodes
                    ):
                        raise ValueError("unrecognized imported next node")
        return children
    finally:
        await close_model(model)
