"""Verify model-reviewed and user-selected reminders through the installed document Pipe."""

import asyncio
import importlib
import os
import sys
import unittest
from contextlib import ExitStack
from datetime import date
from itertools import product
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

workspace = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(workspace.parent), str(workspace / "crates/eip-workbench/host")]
os.environ.setdefault("RUST_EIP_BIN_DIR", str(workspace / "target/debug"))
from tests.eip_webui import load_application_modules

load_application_modules()
workflow = importlib.import_module("tests.test_official_document_processor_pipe")
from native_document_runtime import NativeProcessor, shared_engine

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
from examples.official_document_workflow.domain.workflow import JobPlan
from examples.official_document_workflow.services.clarifications import (
    CalendarClarifications,
)

SPAN = {"source_id": "S1", "start_line": 1, "end_line": 1}


def capture(fn, *args, **kwargs):
    try:
        return fn(*args, **kwargs)
    except (ValueError, OverflowError) as exc:
        return type(exc), str(exc)


def cases():
    for basis, executor, supplied, clause in product(
        ("unspecified", "relative", "explicit", "invalid"),
        (None, "監造"),
        (None, "2026-09-08", "2026-09-07"),
        (
            "請於115年9月8日交件",
            "請核對工程資料",
            "115年9月8日或115年9月9日交件",
            "發文日期：115年9月8日",
        ),
    ):
        event = {
            "status": "current",
            "assignment": {
                "executor": executor,
                "date_basis": basis,
                "anchor_date": "2026-09-08",
            },
            "responsible_party": None,
            "start_date": supplied,
            "end_date": "2026-09-08",
            "evidence_spans": {
                "start_date": [SPAN],
                "end_date": [SPAN],
                "anchor_date": [SPAN],
            },
        }
        yield capture(
            calendar_semantics.assignment_event,
            event,
            {"S1": SimpleNamespace(text=clause)},
        )
    for tracked, when, project, source, decision in product(
        (True, False),
        ("2026-08-01", "2026-08-02"),
        ("工程甲", "工程乙"),
        ("S1", "S2"),
        ("merge", "reject", "keep"),
    ):
        first = {
            "status": "current",
            "project_name": "工程甲",
            "start_date": "2026-08-01",
            "description_spans": [SPAN],
            "preparation_reminders": [{"action": "核對施工計畫"}],
        }
        second = {
            **first,
            "project_name": project,
            "start_date": when,
            "_tracking_reminder_proof": tracked,
            "description_spans": [
                {"source_id": source, "start_line": 2, "end_line": 2}
            ],
            "preparation_reminders": [{"action": "另附紀錄"}],
        }
        checks = [
            {"index": 0, "decision": "keep", "target": None},
            {
                "index": 1,
                "decision": decision,
                "target": 0 if decision == "merge" else None,
            },
        ]
        yield capture(calendar_review.consolidate_events, [first, second], checks)
    for allowed, owner, identity in product(
        ("", " A:X , B:Y ", "Ａ:X"), ("", "A", "B"), ("X", "Y", "", "x")
    ):
        with patch.dict(os.environ, {"EIP_TRACKING_REMINDER_ACCOUNTS": allowed}):
            yield tracking_reminders.enabled_for(owner, identity)
    doc = SimpleNamespace(
        issued=SimpleNamespace(gregorian="2026/08/01"), reference_number="函A"
    )
    meeting = "須提送專案查核成果報告以供審查"
    for quote, status, offset, receipt in product(
        (
            meeting,
            "收文後三天內提送",
            "發文後兩個工作日",
            "115年9月3日辦理",
            "另案\n\n收文後二週",
        ),
        ("current", "historical"),
        (1, 45, 99999999999999999999),
        (
            None,
            relative_dates.ReceiptContext("x", "函A", "2026-08-02"),
            relative_dates.ReceiptContext("y", "函B", "2026-08-02"),
        ),
    ):
        event = {
            "status": status,
            "assignment": {
                "date_basis": "unspecified",
                "tracking_reminder": {
                    "days_after_anchor": offset,
                    "reason": " 啟動稽核 ",
                },
            },
            "evidence_spans": {"action": [SPAN]},
        }
        result = capture(
            tracking_reminders.estimate_tracking_reminder,
            event,
            {"S1": SimpleNamespace(text=quote)},
            doc,
            receipt,
        )
        yield result
        if isinstance(result, dict) and (
            proof := result.get("_tracking_reminder_proof")
        ):
            for evidence in (
                meeting,
                "報告",
                "回報案查核成",
                "報請核查",
                "ＡＢＣ",
                "另一件" * 2700,
                "  ",
            ):
                yield (
                    proof.supports(proof.reminder_date, evidence),
                    proof.audit(),
                    proof.notice(),
                )
    base = {
        "Custom Field1": "函A",
        "Subject": "工程稽核",
        "Start Date": "2026/09/29",
        "Start Time(24hr)": "",
        "End Date": "",
        "End Time(24hr)": "",
        "Custom Field3": "",
        "Custom Field4": "承辦",
        "Custom Field5": "",
        "Description": meeting,
        "All day event": "真",
    }
    rows = [base, {**base, "Subject": "第二件", "Start Date": "2026/12/31"}]
    for n, target, offset, sel, preview in product(
        (0, 1, 2),
        ("single_verified_deadline", "all_verified_deadlines"),
        (-365, -1, 0, 7, 365),
        (None, 0, 1, 7),
        ("none", "write_after_confirmation"),
    ):
        op = {
            "operation": "add_relative_reminder",
            "title": "報告追蹤",
            "target": target,
            "offset_days": offset,
        }
        plan = JobPlan.model_validate(
            {"calendar_operations": [op, op], "eip_calendar": {"request": preview}}
        )
        selected = {} if sel is None else {0: sel}
        result = operations.apply_calendar_operations(
            rows[:n], plan, selected_deadline_indices=selected
        )
        yield (
            result,
            CalendarClarifications._pending_deadline_options(tuple(rows[:n])),
            CalendarClarifications._first_resolvable_reminder_operation(
                tuple(rows[:n]), plan, result, selected_deadline_indices=selected
            ),
        )
    for minutes, days, action, selected in product(
        (1, 7, 60, 179),
        (1, 3, 72, 1000000000000000000000),
        ("準備稽核", "準備" + "報告" * 49, "  "),
        (True, False),
    ):
        suggestion = {
            "start_time": "00:00",
            "end_time": f"{minutes // 60:02}:{minutes % 60:02}",
            "action": action,
            "days_before": days,
            "reason": " 核對附件。 ",
            "evidence_spans": [SPAN],
        }
        event = {
            "status": "current",
            "preparation_reminders": [suggestion, suggestion],
            "project_name": "國道工程",
        }
        source = SimpleNamespace(text="工程稽核")
        analysis = {
            "accepted_events": [event],
            "sources": {"S1": source},
            "rows": [base],
            "primary": "S1",
            "document": doc,
        }
        calendar = SimpleNamespace(
            events=lambda *_, enabled=selected: (None, [base] if enabled else [])
        )
        seen = set()
        yield (
            preparation.preparation_rows(
                calendar, analysis, today=date(2026, 9, 1), seen=seen
            ),
            seen,
        )
    for decision, index, sid, line in product(
        ("keep", "reject", "maybe"), (0, True, 2), ("S1", "foreign"), (1, 2)
    ):
        prop = {"action": "準備稽核", "evidence_spans": [SPAN]}
        analysis = {
            "accepted_events": [{"status": "current", "preparation_reminders": [prop]}],
            "semantic_review": {"approved": True},
            "analysis_input": {"sources": []},
            "sources": {"S1": SimpleNamespace(text=meeting + "\n另一件")},
        }
        result = {
            "checks": [
                {
                    "index": index,
                    "decision": decision,
                    "reason": "已查核",
                    "evidence_spans": [
                        {**SPAN, "source_id": sid, "start_line": line, "end_line": line}
                    ],
                }
            ]
        }
        pipe = SimpleNamespace(analyze_text=AsyncMock(return_value=result))
        yield capture(
            asyncio.run, preparation_review.reviewed_preparations(pipe, analysis)
        )
        pipe.analyze_text.assert_awaited_once()


def main():
    expected = list(cases())
    engine = shared_engine()
    with ExitStack() as stack:
        names = (
            "reminder_opt_in",
            "tracking_candidate",
            "tracking_reason",
            "tracking_date",
            "tracking_allowed_text",
            "tracking_supports",
            "preparation_anchor",
            "preparation_earliest",
            "preparation_projection",
            "checked_preparations",
            "user_reminder_rows",
            "reminder_options",
            "unresolved_reminder",
            "check_assignment",
            "assignment_changes",
            "reviewed_calendar_groups",
        )
        spies = {
            name: stack.enter_context(
                patch.object(engine, name, wraps=getattr(engine, name))
            )
            for name in names
        }
        NativeProcessor(pending=workflow.PendingClarificationStore())
        for index, (actual, original) in enumerate(zip(cases(), expected, strict=True)):
            assert actual == original, (index, actual, original)
        assert all(s.call_count for s in spies.values()), {
            n: s.call_count for n, s in spies.items()
        }
        modules = (
            "test_eip_tracking_reminders",
            "test_eip_preparation_review",
            "test_official_preparation",
            "test_official_document_workflow",
            "test_calendar_stage",
            "test_eip_calendar_assignment",
            "test_eip_calendar_review",
            "test_official_document_processor_pipe.PendingCalendarClarificationPipeTests",
            "test_official_upload_groups",
        )
        suite = unittest.defaultTestLoader.loadTestsFromNames(
            ["tests." + name for name in modules]
        )
        assert unittest.TextTestRunner(verbosity=1).run(suite).wasSuccessful()
    print(
        f"{len(expected)} original/Rust reminder, projection, authorization and preview results matched"
    )


if __name__ == "__main__":
    main()
