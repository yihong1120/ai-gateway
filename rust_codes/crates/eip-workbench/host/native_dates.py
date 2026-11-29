"""Preserve WebUI's validated event and proof objects around the Rust date engine."""

import json
import re
from zoneinfo import ZoneInfo

from pydantic import TypeAdapter

from examples.official_document_workflow.application import calendar_review
from examples.official_document_workflow.domain.calendar import (
    calendar_semantics,
    relative_dates,
    rows,
    scheduling,
)

_engine = None
_TAIPEI = ZoneInfo("Asia/Taipei")
_PERIOD = TypeAdapter(relative_dates.RelativeDeadline)
_SUGGESTION = TypeAdapter(scheduling.TentativeSchedule)
_CLOCK_FIELDS = ("Start Time(24hr)", "End Date", "End Time(24hr)")


def encode(value):
    return json.dumps(value, ensure_ascii=False)


def today():
    return relative_dates.datetime.now(_TAIPEI).date().isoformat()


def install(engine):
    global _engine
    if engine is _engine:
        return
    _engine = engine

    def event_date_text(evidence):
        return engine.event_date_lines(
            calendar_semantics.clean_ocr_presentation(evidence).splitlines()
        )

    def literal_date_text(evidence):
        return engine.literal_date_text(
            calendar_semantics.clean_ocr_presentation(evidence)
        )

    def verify_date(value, evidence):
        if value is None:
            return False
        target = engine.literal_date_target(value)
        if target is None:
            # Keep Python's Unicode strptime failure on malformed model field values.
            if not value.isascii() and re.fullmatch(r"\d{4}-\d{2}-\d{2}", value):
                try:
                    calendar_semantics.date(*(int(part) for part in value.split("-")))
                except ValueError:
                    return False
                calendar_semantics.datetime.strptime(value, "%Y-%m-%d")
            return False
        return engine.literal_date_matches(target, literal_date_text(evidence))

    def explicit_source_dates(evidence):
        found, invalid = engine.literal_source_dates(
            literal_date_text(event_date_text(evidence))
        )
        if invalid is not None:
            calendar_semantics.date(*invalid)
        return found

    def schedule_context_years(source_texts):
        return engine.schedule_caption_years(
            [
                calendar_semantics.clean_ocr_presentation(text)
                for text in source_texts or ()
            ]
        )

    def verify_event_date(value, evidence, source_texts=()):
        eligible = event_date_text(evidence)
        if verify_date(value, eligible):
            return True
        target = calendar_semantics.date.fromisoformat(value)
        return engine.schedule_row_day(
            calendar_semantics.clean_ocr_presentation(eligible),
            target.month,
            target.day,
        ) and (schedule_context_years(source_texts) == {target.year})

    def form_date(value):
        return engine.receipt_form_date(value or "")

    def for_document(context, document):
        if not context.received_date or not context.reference_number:
            return None
        return engine.verified_receipt_date(
            context.received_date,
            context.reference_number,
            document.reference_number,
            document.issued.gregorian.replace("/", "-"),
            today(),
        )

    def period_matches(evidence, spec):
        return engine.period_matches(evidence or "", encode(spec))

    def add_days(anchor, spec):
        return engine.relative_add_days(anchor, encode(spec))

    def estimate_event(event, sources, document, receipt_context=None):
        relation = event.get("assignment") or {}
        if (
            event.get("status") != "current"
            or relation.get("date_basis") != "relative"
            or relation.get("relative_deadline") is None
        ):
            return event
        try:
            spec = _PERIOD.validate_python(relation["relative_deadline"])
        except ValueError as exc:
            raise ValueError("相對期限推估欄位格式不完整。") from exc
        refs = event.get("evidence_spans") or {}
        spans = refs.get("start_date") or refs.get("action")
        evidence = "\n".join(
            part[3] for part in calendar_semantics.resolve_spans(spans, sources)
        )
        receipt = None
        if (
            spec["anchor"] == "receipt"
            and isinstance(receipt_context, relative_dates.ReceiptContext)
            and receipt_context.received_date
            and receipt_context.reference_number
        ):
            receipt = (
                receipt_context.received_date,
                receipt_context.reference_number,
                document.reference_number,
                today(),
            )
        result = json.loads(
            engine.relative_date_estimate(
                evidence,
                encode(spec),
                encode(event.get("start_date")),
                encode(event.get("end_date")),
                document.issued.gregorian.replace("/", "-"),
                receipt,
            )
        )
        deadline = result["deadline"]
        return {
            **event,
            "start_date": deadline,
            "end_date": deadline if event.get("end_date") else None,
            "tentative_schedule": None,
            "_relative_date_proof": relative_dates.RelativeDateProof(
                spec_items=tuple(spec.items()),
                reference_number=document.reference_number,
                **result,
            ),
            "evidence_spans": {**refs, "start_date": list(spans)},
            "assignment": {**relation, "anchor_date": result["anchor_date"]},
        }

    def apply_tentative_schedule(row, suggestion):
        if not suggestion or all(row.get(field) for field in _CLOCK_FIELDS):
            return row
        proposed = _SUGGESTION.validate_python(suggestion)
        fields = {
            key: row[key] for key in ("Start Date", *_CLOCK_FIELDS, "Description")
        }
        try:
            projection = json.loads(
                engine.tentative_schedule(encode(fields), encode(proposed))
            )
        except ValueError:
            # Keep the public Python exception detail for malformed legacy date/clock strings.
            for raw, pattern in (
                (row["Start Date"], "%Y/%m/%d"),
                (
                    row["End Date"] or proposed["end_date"],
                    "%Y/%m/%d" if row["End Date"] else "%Y-%m-%d",
                ),
                (row["Start Time(24hr)"] or proposed["start_time"], "%H:%M"),
                (row["End Time(24hr)"] or proposed["end_time"], "%H:%M"),
            ):
                scheduling.datetime.strptime(raw, pattern)
            raise
        return {**row, **projection}

    relative_dates.form_date = form_date
    relative_dates.ReceiptContext.for_document = for_document
    relative_dates.period_matches = period_matches
    relative_dates.add_days = add_days
    relative_dates.estimate_event = estimate_event
    calendar_semantics.event_date_text = event_date_text
    calendar_semantics.literal_date_text = literal_date_text
    calendar_semantics.verify_date = verify_date
    calendar_semantics.explicit_source_dates = explicit_source_dates
    calendar_semantics._schedule_context_years = schedule_context_years
    calendar_semantics.verify_event_date = calendar_review.verify_event_date = (
        verify_event_date
    )
    scheduling.apply_tentative_schedule = rows.apply_tentative_schedule = (
        apply_tentative_schedule
    )
