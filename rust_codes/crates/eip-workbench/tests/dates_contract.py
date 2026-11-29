"""Compare original calendar rules with Rust rules installed by the real document processor."""

import importlib
import itertools
import os
import sys
import unittest
from contextlib import ExitStack
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

workspace = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(workspace.parent), str(workspace / "crates/eip-workbench/host")]
os.environ.setdefault("RUST_EIP_BIN_DIR", str(workspace / "target/debug"))
from tests.eip_webui import load_application_modules

load_application_modules()
workflow = importlib.import_module("tests.test_official_document_processor_pipe")
from native_document_runtime import NativeProcessor, shared_engine

from examples.official_document_workflow.domain.calendar import (
    calendar_semantics,
    rows,
    scheduling,
)
from examples.official_document_workflow.domain.calendar import (
    relative_dates as relative,
)


def spec(days=7, kind="calendar_days", anchor="receipt", inclusive=False):
    return {
        "days": days,
        "day_type": kind,
        "anchor": anchor,
        "include_anchor_day": inclusive,
    }


def outcome(fn, *args):
    try:
        return fn(*args)
    except (TypeError, ValueError) as error:
        return type(error), str(error)


def samples():
    meeting = "9月16日（星期三）申報成果"
    captions = (
        "115年9月預定行程表",
        "本（１１５）年9月份 排程",
        "116年1月時程表",
        "本年9月行程表",
        "民國115年週曆",
        "115年9月\n另一件行程表",
    )
    quotations = (
        "本（115）年9月16日",
        "明(116)年9月16日",
        "明年9月16日",
        "函訂115/09-16",
        "115-9.16號",
        "１１５ 年 ９月 １６日",
        r"\textbf{本（115）年}9月16日",
        "١١٥年٩月١٦日",
        "１１５４５年9月16日",
        "2024-02-29",
        "115年2月29日",
        "115年13月16日",
        "發文日期：115年9月16日",
        "收文日期：\n\n115年9月16日\n請依說明辦理",
        "列印時間：\n\n115年9月15日\n" + meeting,
        "文件匣紀錄時間：115年9月16日\n" + meeting,
        "明日辦理",
        meeting,
    )
    for evidence in quotations:
        yield calendar_semantics.event_date_text(evidence)
        yield calendar_semantics.literal_date_text(evidence)
        yield outcome(calendar_semantics.explicit_source_dates, evidence)
        for candidate in (
            "2026-09-16",
            "2027-09-16",
            "2024-02-29",
            "2026-02-29",
            None,
            "２０２６-０９-１６",
        ):
            yield outcome(calendar_semantics.verify_date, candidate, evidence)
            for context in (
                (),
                *((caption,) for caption in captions),
                captions[:3],
                captions[:2],
            ):
                yield outcome(
                    calendar_semantics.verify_event_date, candidate, evidence, context
                )
    for value in (
        None,
        "１１５ 年９月１日",
        "١١٥年٩月١日",
        "１１５年２月２９日",
        "113年2月29日",
        "2024年2月29日",
        "民國115年09月02日",
        "收文：115年9月1日",
        "20260901",
        "00年1月01日",
        "0000年01月01日",
        "1911年12月31日",
        "9年9月9日",
    ):
        yield relative.form_date(value)
    for anchor, number, unit, include in itertools.product(
        ("收文", "發函", "收到本公文", "接獲本函"),
        ("七", "柒", "７", "兩", "拾壹", "壹佰零玖"),
        ("工作日", "日曆天", "週", "星期", "個曆日"),
        ("（含當日）", "（不含收文日）"),
    ):
        val = {"七": 7, "柒": 7, "７": 7, "兩": 2, "拾壹": 11, "壹佰零玖": 109}[number]
        arg = spec(
            val * (7 if unit in ("週", "星期") else 1),
            "working_days" if unit == "工作日" else "calendar_days",
            "issue" if anchor == "發函" else "receipt",
            include == "（含當日）",
        )
        clause = f"{anchor}後 {number}{unit}內提送{include}"
        for quote in (
            clause,
            clause + "；另" + anchor + "三日內答覆",
            "公文附圖：" + clause,
            clause.replace("後", "；"),
            clause.replace("後", "Ａ" * 33),
        ):
            yield relative.period_matches(quote, arg)
    for quote in (
        "發文日期115年10月7日",
        "文到後2026/9/7日",
        "文到第七日\n期限",
        "函到一週；收文七日",
        "收文三日；發文七日",
        "收文七日；收文七日",
        "看到其他公文七日內完成",
        "收文後壹仟日",
    ):
        for anchor in ("receipt", "issue"):
            yield relative.period_matches(quote, spec(anchor=anchor))
    for anchor, days, kind, include in itertools.product(
        (
            "2024-02-28",
            "20240229",
            "2026-09-04",
            "2026-09-05",
            "2026-W01",
            "2026W016",
            "2025-W52-7",
        ),
        (1, 2, 7, 30, 366, 3660),
        ("calendar_days", "working_days"),
        (True, False),
    ):
        yield relative.add_days(anchor, spec(days, kind, inclusive=include))
    document = SimpleNamespace(
        reference_number="北 市 Ａ７", issued=SimpleNamespace(gregorian="2024/02/28")
    )
    for ref, received in itertools.product(
        ("北市A7", "新北市A7", ""),
        (
            "2024-02-27",
            "2024-02-28",
            "2024-02-29",
            "2099-01-01",
            "",
            None,
        ),
    ):
        yield relative.ReceiptContext("1", ref, received).for_document(document)
    baseline = {
        "Start Date": "2026/09/10",
        "Start Time(24hr)": "",
        "End Date": "",
        "End Time(24hr)": "",
        "Description": "原始內文",
        "Other": "保留",
    }
    for minutes, known_start, known_end, end in itertools.product(
        (1, 7, 11, 73, 121, 1439),
        (False, True),
        (False, True),
        ("", "2026/09/10", "2139/09/10"),
    ):
        row = {
            **baseline,
            "Start Time(24hr)": "00:00" if known_start else "",
            "End Time(24hr)": "23:59" if known_end else "",
            "End Date": end,
        }
        suggestion = {
            "start_time": "00:00",
            "end_date": "2026-09-10",
            "end_time": f"{minutes // 60:02}:{minutes % 60:02}",
            "reason": " \x1d 測試暫排。 ",
        }
        result = rows.apply_tentative_schedule(row, suggestion)
        yield (result, result is row)
    for end_date in ("2026-09-09", "2026-09-12", "2026-02-30"):
        try:
            scheduling.apply_tentative_schedule(
                baseline,
                {
                    "start_time": "12:00",
                    "end_time": "13:00",
                    "end_date": end_date,
                    "reason": "測試",
                },
            )
        except ValueError as exc:
            yield str(exc)
        else:
            raise AssertionError("accepted an invalid schedule")
    sources = {
        "S2": workflow.PIPE_MODULE.CloudSemanticSource(
            "附件\n收文後七日內提送。\n發文後七個工作日內辦理。", "native_pdf_text"
        )
    }
    for status, spans, anchor, receipt in itertools.product(
        ("current", "needs_review", "cancelled"),
        (("S2", 2), ("S2", 3), ("S1", 2), ("S2", 9)),
        ("receipt", "issue"),
        (
            None,
            relative.ReceiptContext("X", "北市A7", "2024-03-04"),
            relative.ReceiptContext("X", "另件", "2024-03-04"),
            {"reference_number": "北市A7", "received_date": "2024-03-04"},
        ),
    ):
        sid, line = spans
        clauses = [{"source_id": sid, "start_line": line, "end_line": line}]
        event = {
            "status": status,
            "assignment": {
                "date_basis": "relative",
                "relative_deadline": spec(
                    kind="working_days" if anchor == "issue" else "calendar_days",
                    anchor=anchor,
                ),
            },
            "evidence_spans": {"action": clauses},
            "start_date": None,
        }
        try:
            result = relative.estimate_event(event, sources, document, receipt)
        except ValueError as exc:
            yield str(exc)
        else:
            proof = result.get("_relative_date_proof")
            yield (
                result,
                result is event,
                None
                if proof is None
                else (
                    proof.audit(),
                    proof.notice(),
                    proof.supports(
                        proof.deadline, sources["S2"].text.splitlines()[line - 1]
                    ),
                ),
            )


def main():
    engine = shared_engine()
    assert engine is not None
    expected = list(samples())
    with ExitStack() as stack:
        names = (
            "receipt_form_date",
            "verified_receipt_date",
            "period_matches",
            "relative_add_days",
            "relative_date_estimate",
            "tentative_schedule",
            "event_date_lines",
            "literal_date_text",
            "literal_date_target",
            "literal_date_matches",
            "literal_source_dates",
            "schedule_row_day",
            "schedule_caption_years",
        )
        spies = {
            name: stack.enter_context(
                patch.object(engine, name, wraps=getattr(engine, name))
            )
            for name in names
        }
        NativeProcessor(pending=workflow.PendingClarificationStore())
        for index, (actual, original) in enumerate(
            zip(samples(), expected, strict=True)
        ):
            assert actual == original, (index, actual, original)
        assert all(spy.call_count for spy in spies.values()), {
            k: v.call_count for k, v in spies.items()
        }
        modules = (
            "test_eip_relative_dates",
            "test_official_tentative_schedule",
            "test_eip_tracking_reminders",
            "test_eip_calendar_semantics",
            "test_eip_group_processing",
            "test_eip_calendar_assignment",
            "test_eip_calendar_review",
        )
        suite = unittest.defaultTestLoader.loadTestsFromNames(
            ["tests." + name for name in modules]
        )
        assert unittest.TextTestRunner(verbosity=1).run(suite).wasSuccessful()
    print(
        f"Document calendar dates matched {len(expected)} Python results through the installed Rust engine"
    )


if __name__ == "__main__":
    main()
