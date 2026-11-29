"""Connect EIP's authenticated snapshots to the native evidence comparison."""

import json


def install(engine):
    from examples.official_document_workflow.domain.calendar import (
        deduplication as rules,
    )
    from examples.official_document_workflow.infrastructure.eip import (
        calendar_reconciliation as live,
    )
    from examples.official_document_workflow.infrastructure.eip import calendar_sync

    def call(op, left, right=None):
        return json.loads(
            engine.calendar_evidence(
                op,
                json.dumps(left, ensure_ascii=False),
                None if right is None else json.dumps(right, ensure_ascii=False),
            )
        )

    def duty(left, right, *, exact_work=True):
        return call("same_duty" if exact_work else "possible_duty", left, right)

    def days(event):
        return tuple(call("original_days", event))

    def compare(
        detail, fields, user_id, event_id, *, expected_owner=None, occurrence_day=None
    ):
        if not detail or len(detail[0]) < 43:
            raise ValueError("EIP 既有行程詳細資料不完整，未新增；請稍後重新核對。")
        if detail[0][0] != event_id or detail[0][2] != (expected_owner or user_id):
            raise ValueError("EIP 既有行程擁有人不符，未認領或新增行程。")
        existing = live.existing_snapshot(detail)
        if occurrence_day is not None:
            existing["start_date"] = existing["end_date"] = occurrence_day
        return (
            "same"
            if call("compare", live.incoming_snapshot(fields), existing)
            else "conflict"
        )

    rules.canonical_source = lambda value: json.loads(
        engine.calendar_evidence("canonical", value)
    )
    rules.stable_event_facts = calendar_sync.stable_event_facts = lambda event: call(
        "stable", event
    )
    rules.original_schedule_days = live.original_schedule_days = days
    rules.compatible_facts = lambda left, right: call("compatible", left, right)
    rules.clock_compatible = lambda left, right: call("clock_compatible", left, right)
    rules.same_event_schedule = lambda left, right: call("same_schedule", left, right)
    rules.manual_preferred = lambda left, right: call("manual_preferred", left, right)
    rules.same_source_duty = duty
    live.compare = compare

    from examples.official_document_workflow.domain.calendar import match_review

    def apply_check(context, check):
        return json.loads(
            engine.apply_calendar_review(
                json.dumps(context, ensure_ascii=False), check.model_dump_json()
            )
        )

    match_review.apply_check = apply_check

    from native_review_batch import install as install_review_batch

    install_review_batch(engine, match_review, calendar_sync)

    if hasattr(engine, "VisibleCalendarSearch"):

        async def inspect(client, lines):
            search = engine.VisibleCalendarSearch(client.user_id, lines)
            reply = None
            while True:
                step = json.loads(search.advance(reply))
                if "result" in step:
                    return step["result"]
                if step["op"] == "list":
                    result = await client.rpc(
                        "List",
                        ap_name="cm",
                        start_date=step["start"],
                        end_date=step["end"],
                        __tag="event_list",
                        strict_json=True,
                    )
                else:
                    result = await client.calendar_detail(step["id"])
                reply = json.dumps(result, ensure_ascii=False)

        live.inspect_imports = inspect

        from native_calendar_supersession import install as install_cleanup

        install_cleanup(engine)
