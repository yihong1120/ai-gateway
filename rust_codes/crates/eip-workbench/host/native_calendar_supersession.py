"""Run native cleanup under the existing account lock using its authenticated EIP session."""

import asyncio
import json

from examples.shared.runtime.io import run_sync


def install(engine):
    from examples.official_document_workflow.infrastructure.eip import (
        calendar_supersession,
    )
    from examples.official_document_workflow.infrastructure.eip.calendar_supersession import (
        read_bytes,
    )

    async def reconcile(
        client, history, journal, *, allowed=object, authorize=None, keys=None
    ):
        if (history.store.dsn, history.store.schema) != (journal.dsn, journal.schema):
            raise ValueError("行程來源與寫入收條不在同一資料庫，未清理。")
        owner = client.user_id
        running = set()
        closed = False

        async def perform(op, value):
            if op == "guard":
                if not await run_sync(allowed):
                    raise ValueError("綁定變更或自動處理暫停，未清理行程。")
                if authorize is not None:
                    await authorize()
            elif op == "due":
                due = history.due
                if getattr(due, "__func__", None) is getattr(
                    due, "_native_full_calendar_history", False
                ):
                    return await run_sync(history.due_for_cleanup, owner, keys)
                rows = await run_sync(due, owner, keys)
                return [
                    {key: row[key] for key in ("source_key", "event_id", "value")}
                    for row in rows
                ]
            elif op == "key":
                return journal.key(owner, {"calendar_manual_supersession_v1": value})
            elif op == "status":
                return await run_sync(journal.status, value)
            elif op == "statuses":
                return await run_sync(journal.statuses, value)
            elif op == "matches":
                return await client.calendar_import_matches([value])
            elif op == "managed":
                return await run_sync(history.managed, value)
            elif op == "unresolved":
                return await run_sync(history.unresolved_creation, value)
            elif op == "state":
                await run_sync(history.state, owner, *value)
            elif op == "detail":
                return await client.calendar_detail(value)
            elif op == "download":
                stream = await client.download(value["url"], value["name"])
                return await run_sync(read_bytes, stream)
            elif op == "backup":
                await run_sync(history.backup, owner, *value)
            elif op == "reserve":
                return await run_sync(journal.reserve_event, value)
            elif op == "delete":
                await client.rpc(
                    "Delete",
                    ap_name="cm",
                    event_id=value,
                    __tag="delitem",
                    strict_json=True,
                )
            elif op == "list":
                return await client.rpc(
                    "List",
                    ap_name="cm",
                    start_date=value,
                    end_date=value,
                    __tag="event_list",
                    strict_json=True,
                )
            elif op == "done":
                await run_sync(journal.done, value)
            elif op == "attention":
                return await run_sync(history.attention, owner)
            else:
                raise ValueError("未知的行程核對操作。")

        async def dispatch(op, raw):
            if closed:
                raise asyncio.CancelledError()
            task = asyncio.current_task()
            running.add(task)
            try:
                result = await perform(op, json.loads(raw))
                if op == "download":
                    return result
                return json.dumps(result, ensure_ascii=False)
            finally:
                running.discard(task)

        async with journal.calendar_lock():
            try:
                return json.loads(
                    await engine.reconcile_managed_calendar(owner, dispatch)
                )
            finally:
                closed = True
                pending = list(running)
                for task in pending:
                    task.cancel()
                if pending:
                    await asyncio.gather(*pending, return_exceptions=True)

    calendar_supersession.reconcile = reconcile
