"""Adapt recipient-bound date proofs and the admitted WebUI model to the native reviewer."""

import json

from examples.official_document_workflow.application import calendar_review, multi_agent


def install(engine):
    def candidate(event):
        # The model cannot supply either of these private calculator objects.
        relative = event.get("_relative_date_proof")
        tracking = event.get("_tracking_reminder_proof")
        value = {"event": {k: v for k, v in event.items() if not k.startswith("_")}}
        if isinstance(relative, calendar_review.RelativeDateProof):
            value["relative"] = relative.audit()
        if isinstance(tracking, calendar_review.TrackingReminderProof):
            value["tracking"] = tracking.audit()
            value["action_evidence"] = tracking.action_evidence
        return value

    def readings(sources):
        return [
            {
                "source_id": key,
                "lines": source.text.splitlines(),
                "structural_lines": list(getattr(source, "structural_lines", ())),
            }
            for key, source in sources.items()
        ]

    def optional_fields(event, sources):
        if event.get("status") != "current" or event.get("evidence_spans") is None:
            return event
        native = engine.CalendarSemanticReview(
            json.dumps(
                {"sources": readings(sources), "candidates": []}, ensure_ascii=False
            )
        )
        private = {k: v for k, v in event.items() if k.startswith("_")}
        public = {k: v for k, v in event.items() if not k.startswith("_")}
        grounded = json.loads(
            native.optional_fields(json.dumps(public, ensure_ascii=False))
        )
        return {**private, **grounded}

    async def review_calendar(pipe, request, events, sources):
        native = engine.CalendarSemanticReview(
            json.dumps(
                {
                    "sources": readings(sources),
                    "candidates": [
                        candidate(e) for e in events if e.get("status") == "current"
                    ],
                    "model_sources": request["sources"],
                    "shared": getattr(pipe, "analysis_results", None) is not None,
                },
                ensure_ascii=False,
            )
        )
        proposal = json.loads(native.prepare())
        result = await calendar_review.analyze_content(
            pipe,
            calendar_review.module.CloudSemanticSource(
                text=json.dumps(
                    proposal["message"], ensure_ascii=False, separators=(",", ":")
                ),
                kind="paddle_layout_ocr",
            ),
            stage="calendar-source-review",
            prompt=proposal["prompt"],
            schema=calendar_review.CALENDAR_REVIEW_SCHEMA,
            revisions=request.get("document_revisions", ()),
        )
        return json.loads(native.verify(json.dumps(result, ensure_ascii=False)))

    if (
        getattr(
            calendar_review.review_calendar, "_native_calendar_semantic_engine", None
        )
        is not engine
    ):
        from examples.official_document_workflow.domain.calendar import (
            calendar_semantics,
        )

        calendar_semantics.optional_event_fields = optional_fields
        review_calendar._native_calendar_semantic_engine = engine
        calendar_review.review_calendar = multi_agent.review_calendar = review_calendar
