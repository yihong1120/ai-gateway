"""Execute the native import controller's I/O in the caller's authenticated WebUI task."""

import json
from contextlib import AsyncExitStack
from examples.shared.runtime.io import run_sync


def install(module):
    from examples.official_document_workflow.infrastructure.eip import calendar_sync

    async def write_events(adapter, events, journal, allowed=object, *, reviewer=None):
        # Only the existence of source provenance and its manifest pair enters
        # the controller. Files, bodies and session cookies stay in the host.
        plan = module.ConfirmedCalendarWrite(
            json.dumps(
                [
                    {
                        "row": {
                            "_eip_origin": {"known": True}
                            if e.get("row", {}).get("_eip_origin")
                            else None
                        },
                        "source_batch": e.get("source_batch"),
                    }
                    for e in events
                ],
                ensure_ascii=False,
            )
        )
        async with AsyncExitStack() as contexts:
            reply = None
            receipt = None
            while True:
                step = json.loads(plan.advance(json.dumps(reply)))
                if "result" in step:
                    return step["result"]
                op, index = step["op"], step["index"]
                event = events[index] if index < len(events) else {}
                aliases = event.get("aliases", ())
                reply = None
                if op == "allowed":
                    reply = bool(await run_sync(allowed))
                elif op == "states":
                    reply = list(
                        (
                            await run_sync(calendar_sync.event_states, events, journal)
                        ).values()
                    )
                elif op == "lock":
                    await contexts.enter_async_context(journal.calendar_lock())
                elif op == "reconcile":
                    reconcile = getattr(adapter, "reconcile_calendar", None)
                    if reconcile is not None:
                        keys = list(
                            dict.fromkeys(
                                key
                                for e in events
                                for key in (e["key"], *e.get("aliases", ()))
                            )
                        )
                        await reconcile(journal, allowed=allowed, keys=keys)
                elif op in ("matches", "match_one"):
                    scope = events if op == "matches" else [event]
                    states = await calendar_sync.check_existing_events(
                        scope,
                        journal,
                        adapter.calendar_import_matches,
                        block_conflicts=True,
                        reviewer=reviewer,
                    )
                    matches = [
                        [
                            e["key"] in states,
                            e.get("existing_match", {}).get("status") == "existing",
                        ]
                        for e in scope
                    ]
                    reply = matches if op == "matches" else matches[0][1]
                elif op == "source":
                    await run_sync(journal.reserve_source_batch, *event["source_batch"])
                elif op == "reserve":
                    reply = await run_sync(journal.reserve_event, event["key"], aliases)
                elif op == "adopt":
                    receipt = event["existing_match"]["receipt"]
                    await run_sync(
                        journal.done, event["key"], aliases=aliases, receipt=receipt
                    )
                    event["existing_receipt"] = receipt
                elif op == "begin":
                    begin = getattr(adapter, "begin_calendar_creation", None)
                    if begin is not None:
                        await begin(event["line"], event["key"])
                elif op == "commit":
                    receipt = await adapter.commit(event["line"])
                elif op == "track":
                    track = getattr(adapter, "record_calendar_creation", None)
                    if track is not None:
                        await track(
                            event["line"], event["key"], receipt, aliases=aliases
                        )
                elif op == "finish":
                    await run_sync(
                        journal.done, event["key"], aliases=aliases, receipt=receipt
                    )
                    event["receipt"] = receipt
                else:
                    raise RuntimeError("Unknown calendar I/O request.")

    calendar_sync.write_events = write_events
