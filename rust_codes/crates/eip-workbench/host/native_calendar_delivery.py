"""Perform the native follow-up plan's authorized I/O using the active EIP session."""

import hashlib
import json

from examples.shared.runtime.io import run_sync


def install(engine):
    from examples.official_document_workflow.infrastructure.eip import calendar_sync

    async def run(kind, adapter, events, files, journal, allowed):
        metadata = [
            {
                field: event.get(field)
                for field in (
                    "line",
                    "receipt",
                    "project_match",
                    "project_assignment_receipt",
                )
            }
            for event in events
        ]
        digests = [
            (name, hashlib.sha256(payload).hexdigest()) for name, payload in files
        ]
        plan = engine.CalendarDelivery(
            kind,
            getattr(adapter, "user_id", ""),
            json.dumps(metadata),
            json.dumps(digests),
        )
        reply = None
        key = None
        while True:
            step = json.loads(plan.advance(json.dumps(reply)))
            if "result" in step:
                return step["result"]
            op, value = step["op"], step["value"]
            event = events[step["index"]]
            reply = None
            if op == "allowed":
                reply = bool(await run_sync(allowed))
            elif op == "reserve":
                key = journal.key(adapter.user_id, value)
                reply = await run_sync(journal.reserve_event, key)
            elif op == "assign":
                reply = await adapter.assign_calendar_project(
                    value["event_id"],
                    event["line"],
                    value["project_id"],
                    sharing=value["sharing"],
                )
            elif op == "attach":
                event_id = value.pop("event_id")
                reply = await adapter.attach_calendar_files(
                    event_id, event["line"], files, **value
                )
            elif op == "done":
                await run_sync(journal.done, key, receipt=value)
            elif op == "project_receipt":
                event["project_assignment_receipt"] = value
            elif op == "attachment_receipt":
                event["attachment_receipt"] = value
            else:
                raise RuntimeError("Unknown calendar delivery operation.")

    async def projects(adapter, events, journal, allowed=object):
        return await run("project", adapter, events, [], journal, allowed)

    async def attachments(adapter, events, files, journal, allowed=object):
        return await run("attach", adapter, events, files, journal, allowed)

    calendar_sync.write_project_assignments = projects
    calendar_sync.write_attachments = attachments
