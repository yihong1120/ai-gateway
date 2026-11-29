"""Keep WebUI storage, cited-source authorization and model review at their existing boundaries."""

import json
import os
import sys
from datetime import date

from pydantic import TypeAdapter

from examples.official_document_workflow.application import (
    calendar_review,
    preparation_review,
)
from examples.official_document_workflow.domain.calendar import (
    calendar_semantics,
    operations,
    preparation,
    relative_dates,
    tracking_reminders,
)

_TRACKING = TypeAdapter(tracking_reminders.TrackingReminder)
_PREPARATION = TypeAdapter(preparation.PreparationReminder)
_INVALID = "有 AI 準備建議的內容、時段或依據未通過檢查，未加入提醒；原定行程保留。"
_engine = None


def dump(data):
    return json.dumps(data, ensure_ascii=False, separators=(",", ":"))


def install(engine):
    global _engine
    clarifications = sys.modules.get(
        "examples.official_document_workflow.services.clarifications"
    )
    if engine is _engine and (
        clarifications is None
        or clarifications.CalendarClarifications._pending_deadline_options.__module__
        == __name__
    ):
        return
    _engine = engine

    def enabled_for(owner, identity):
        return bool(
            owner
            and identity
            and engine.reminder_opt_in(
                str(owner),
                str(identity),
                os.getenv("EIP_TRACKING_REMINDER_ACCOUNTS", ""),
            )
        )

    def estimate_tracking_reminder(event, sources, document, receipt_context=None):
        relation = event.get("assignment") or {}
        if not engine.tracking_candidate(
            event.get("status") or "",
            relation.get("date_basis") or "",
            bool(relation.get("tracking_reminder")),
            any(
                event.get(k)
                for k in ("start_date", "end_date", "start_time", "end_time")
            ),
        ):
            return event
        try:
            suggestion = _TRACKING.validate_python(relation["tracking_reminder"])
        except ValueError as error:
            raise ValueError("AI 追蹤提醒的天數或理由格式無效。") from error
        reason = engine.tracking_reason(suggestion["reason"])
        refs = event.get("evidence_spans") or {}
        spans = refs.get("action")
        evidence = "\n".join(
            p[3] for p in calendar_semantics.resolve_spans(spans, sources)
        )
        has_date = bool(
            calendar_semantics.explicit_source_dates(
                calendar_semantics.event_date_text(evidence)
            )
        )
        if not engine.tracking_allowed_text(evidence, has_date):
            return event
        receipt = (
            receipt_context.for_document(document)
            if isinstance(receipt_context, relative_dates.ReceiptContext)
            else None
        )
        offset = suggestion["days_after_anchor"]
        anchor, source, deadline = engine.tracking_date(
            document.issued.gregorian.replace("/", "-"), str(offset), receipt
        )
        proof = tracking_reminders.TrackingReminderProof(
            anchor,
            source,
            offset,
            deadline,
            reason,
            evidence,
            document.reference_number,
        )
        return {
            **event,
            "start_date": deadline,
            "end_date": None,
            "tentative_schedule": None,
            "_tracking_reminder_proof": proof,
            "evidence_spans": {**refs, "start_date": list(spans)},
        }

    def assignment_event(
        event,
        sources,
        primary_source_id=None,
        *,
        document=None,
        estimate_relative_dates=False,
        estimate_tracking_reminders=False,
        receipt_context=None,
    ):
        if event.get("status") != "current" or "assignment" not in event:
            return event
        relation = event["assignment"]
        basis = relation.get("date_basis") or ""
        engine.check_assignment(
            basis, relation.get("executor"), event.get("responsible_party")
        )
        refs = {k: list(v) for k, v in (event.get("evidence_spans") or {}).items()}
        candidate = {**event, "evidence_spans": refs}
        if document is not None:
            if estimate_relative_dates:
                candidate = relative_dates.estimate_event(
                    candidate, sources, document, receipt_context
                )
                if isinstance(
                    candidate.get("_relative_date_proof"),
                    relative_dates.RelativeDateProof,
                ):
                    return candidate
            if estimate_tracking_reminders:
                candidate = estimate_tracking_reminder(
                    candidate, sources, document, receipt_context
                )
                if isinstance(
                    candidate.get("_tracking_reminder_proof"),
                    tracking_reminders.TrackingReminderProof,
                ):
                    return candidate

        def quote(field):
            return "\n".join(
                part[3]
                for part in calendar_semantics.resolve_spans(refs.get(field), sources)
            )

        def verify(value, evidence):
            return calendar_semantics.verify_event_date(
                value, evidence, [s.text for s in sources.values()]
            )

        anchor = relation.get("anchor_date")
        anchored = (
            basis != "relative"
            or not anchor
            or calendar_semantics.verify_date(anchor, quote("anchor_date"))
        )
        source_dates, verified, compact = [], False, ""
        if basis == "explicit":
            if (
                not candidate.get("start_date")
                and candidate.get("end_date")
                and not candidate.get("start_time")
                and refs.get("end_date")
                and verify(candidate["end_date"], quote("end_date"))
            ):
                candidate["start_date"] = candidate["end_date"]
                refs["start_date"] = list(refs["end_date"])
            if candidate.get("start_date"):
                proof = quote("start_date")
                source_dates = list(calendar_semantics.explicit_source_dates(proof))
                verified = verify(candidate["start_date"], proof)
                compact = calendar_semantics.compact(
                    calendar_semantics.event_date_text(proof)
                )
        patch = json.loads(
            engine.assignment_changes(
                basis,
                bool(anchor),
                bool(anchored),
                candidate.get("start_date"),
                candidate.get("end_date"),
                verified,
                source_dates,
                compact,
            )
        )
        return {**candidate, **patch}

    def consolidate_events(events, checks):
        current = [e for e in events if e.get("status") == "current"]
        fields = (
            "project_name",
            "start_date",
            "start_time",
            "end_date",
            "end_time",
            "description_spans",
            "preparation_reminders",
        )
        projected = [
            {
                **{key: e[key] for key in fields if key in e},
                "tracking": bool(e.get("_tracking_reminder_proof")),
            }
            for e in current
        ]
        return [
            {**current[index], **changes}
            for index, changes in json.loads(
                engine.reviewed_calendar_groups(dump(projected), dump(checks))
            )
        ]

    def supports(proof, value, evidence):
        return bool(
            isinstance(value, str)
            and engine.tracking_supports(
                value,
                proof.reminder_date,
                proof.anchor_date,
                str(proof.days_after_anchor),
                proof.action_evidence,
                evidence,
            )
        )

    async def reviewed_preparations(pipe, analysis):
        entries = [
            (event, suggestion)
            for event in analysis.get("accepted_events", [])
            for suggestion in event.get("preparation_reminders", [])
        ]
        if (
            not entries
            or analysis.get("semantic_review", {}).get("approved") is not True
        ):
            return []
        proposals = []
        for i, (event, suggestion) in enumerate(entries):
            recorded = (
                preparation_review.neutral_event(event)
                if getattr(pipe, "analysis_results", None) is not None
                else event
            )
            proposals.append(
                {
                    "index": i,
                    "event": {
                        k: v
                        for k, v in recorded.items()
                        if not k.startswith("_") and k != "preparation_reminders"
                    },
                    "suggestion": suggestion,
                }
            )
        body = {
            "sources": analysis["analysis_input"]["sources"],
            "suggestions": proposals,
        }
        reply = await preparation_review.analyze_content(
            pipe,
            preparation_review.module.CloudSemanticSource(
                text=json.dumps(body, ensure_ascii=False), kind="paddle_layout_ocr"
            ),
            stage="preparation-review",
            prompt=preparation_review.PROMPT,
            schema=preparation_review.SCHEMA,
            revisions=analysis["analysis_input"].get("document_revisions", ()),
        )

        def resolve(raw):
            return [
                (sid, start, end)
                for sid, start, end, _ in calendar_semantics.resolve_spans(
                    json.loads(raw), analysis["sources"]
                )
            ]

        return engine.checked_preparations(
            dump(reply),
            dump([s.get("evidence_spans") or [] for _, s in entries]),
            resolve,
        )

    def preparation_rows(calendar, analysis, *, today, seen):
        def key(row):
            return tuple(engine.preparation_anchor(dump(row)))

        anchors = {key(row): row for row in analysis["rows"]}
        additions, notices = [], []
        document = analysis["document"]
        issued = document.issued.gregorian.replace("/", "-")
        earliest = engine.preparation_earliest(today.isoformat(), issued)
        for event in analysis.get("accepted_events", []):
            suggestions = event.get("preparation_reminders") or []
            if not suggestions or event.get("status") != "current" or not anchors:
                continue
            _, projected = calendar.events(
                {"events": [event], "primary_source_id": analysis["primary"]},
                analysis["sources"],
                document,
            )
            if not projected or (base := anchors.get(key(projected[0]))) is None:
                continue
            for raw in suggestions:
                try:
                    suggestion = _PREPARATION.validate_python(raw)
                    calendar_semantics.resolve_spans(
                        suggestion["evidence_spans"], analysis["sources"]
                    )
                except ValueError:
                    notices.append(_INVALID)
                    continue
                project = event.get("project_name") or ""
                result = json.loads(
                    engine.preparation_projection(
                        dump(base),
                        dump(
                            {
                                **suggestion,
                                "days_before": str(suggestion["days_before"]),
                            }
                        ),
                        project,
                        earliest,
                    )
                )
                if "notice" in result:
                    notices.append(result["notice"])
                    continue
                group = (
                    date.fromisoformat(result["anchor"]),
                    base["Start Time(24hr)"],
                    project or base["Custom Field1"],
                    date.fromisoformat(result["scheduled"]),
                    calendar_semantics.compact(suggestion["action"].strip()),
                )
                if group not in seen:
                    seen.add(group)
                    additions.append({**base, **result["changes"]})
        return additions, list(dict.fromkeys(notices))

    def apply_calendar_operations(rows, plan, *, selected_deadline_indices=None):
        base = tuple(dict(row) for row in rows)
        ops = [
            (op.title, op.target, op.offset_days, op.all_day)
            for op in plan.calendar_operations
        ]
        selected = selected_deadline_indices or {}
        bounded = {
            index: choice if 0 <= choice < len(base) else -1
            for index in range(len(ops))
            if (choice := selected.get(index)) is not None
        }
        result = json.loads(
            engine.user_reminder_rows(
                dump(base),
                ops,
                bounded,
                plan.eip_calendar.request != "none",
            )
        )
        preview = (
            None
            if result["unique"] is None
            else operations.EipSyncPreview(result["unique"], True)
        )
        return operations.CalendarTransformResult(
            base
            + tuple(
                {**base[index], **reminder} for index, reminder in result["additions"]
            ),
            tuple(
                operations.CalendarOperationReport(**report)
                for report in result["reports"]
            ),
            preview,
        )

    def first_resolvable(
        calendar_rows, job_plan, calendar_transform, *, selected_deadline_indices=None
    ):
        if len(calendar_rows) < 2:
            return None
        states = [
            (op.operation, op.target, report.applied, report.clarification)
            for op, report in zip(
                job_plan.calendar_operations, calendar_transform.reports
            )
        ]
        return engine.unresolved_reminder(
            len(calendar_rows),
            states,
            set(range(len(states))).intersection(selected_deadline_indices or ()),
        )

    def options(calendar_rows):
        return tuple(
            engine.reminder_options(
                [str(row.get("Start Date", "")) for row in calendar_rows]
            )
        )

    tracking_reminders.enabled_for = enabled_for
    tracking_reminders.estimate_tracking_reminder = estimate_tracking_reminder
    tracking_reminders.TrackingReminderProof.supports = supports
    preparation.preparation_rows = preparation_rows
    preparation_review.reviewed_preparations = reviewed_preparations
    operations.apply_calendar_operations = apply_calendar_operations
    calendar_semantics.assignment_event = assignment_event
    calendar_review.consolidate_events = consolidate_events

    # Modules which import functions by value may be loaded before the native Pipe.
    # Avoid importing the WebUI-backed services into standalone calendar consumers.
    for suffix, names in {
        "application.multi_agent": {
            "preparation_rows": preparation_rows,
            "reviewed_preparations": reviewed_preparations,
            "consolidate_events": consolidate_events,
        },
        "application.upload_batch": {"preparation_rows": preparation_rows},
        "application.calendar_stage": {
            "apply_calendar_operations": apply_calendar_operations
        },
        "services.clarifications": {
            "apply_calendar_operations": apply_calendar_operations
        },
        "services.processor": {"apply_calendar_operations": apply_calendar_operations},
    }.items():
        mod = sys.modules.get("examples.official_document_workflow." + suffix)
        if mod is not None:
            for name, fn in names.items():
                setattr(mod, name, fn)
    # This class reaches the real WebUI models. It is installed by the processor
    # after those models are available, including when the calendar host loads first.
    mod = sys.modules.get("examples.official_document_workflow.services.clarifications")
    if mod is not None:
        mod.CalendarClarifications._pending_deadline_options = staticmethod(options)
        mod.CalendarClarifications._first_resolvable_reminder_operation = staticmethod(
            first_resolvable
        )
