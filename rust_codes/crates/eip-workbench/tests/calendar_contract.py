"""Check the installed Rust callbacks against the original EIP format and owned readback."""

from pathlib import Path
import os
import sys
import unittest

HERE = Path(__file__).resolve()
ROOT = HERE.parents[4]
sys.path[:0] = [str(ROOT), str(HERE.parents[1] / "host")]
os.environ["PYTHON_DOTENV_DISABLED"] = "1"
os.environ.setdefault("RUST_EIP_BIN_DIR", str(ROOT / "rust_codes/target/debug"))

from examples.official_document_workflow.infrastructure.eip import (
    calendar_verification,
    netask,
)
from native_calendar import install


def result(function, *args, **kwargs):
    try:
        return True, function(*args, **kwargs)
    except ValueError as error:
        return False, str(error)


def compare_reviews():
    from copy import deepcopy
    from itertools import product
    from examples.official_document_workflow.domain.calendar import match_review
    from tests.test_eip_shared_revisions import answer, context

    records = []
    for verdict, comparison, field, proof in product(
        ["duplicate", "revision", "distinct", "uncertain"],
        ["same", "conflict"],
        [
            None,
            ("start_time", "630"),
            ("all_day", "1"),
            ("start_date", "2026-09-16"),
            ("title", "第10次安全衛生協議組織會議"),
        ],
        ["valid", "unknown-project", "repeated", "missing", "false-citation"],
    ):
        value = context()
        existing = value["candidates"][0]
        existing["comparison"] = comparison
        if field:
            existing["event"][field[0]] = field[1]
        response = answer(verdict)["checks"][0]
        item = response["candidates"][0]
        proofs = item["identity_evidence"]
        if proof == "unknown-project":
            proofs[1]["existing_quote"] = "找不到的工程"
        elif proof == "repeated":
            proofs[2] = deepcopy(proofs[1])
        elif proof == "missing":
            proofs.clear()
        elif proof == "false-citation":
            item["existing_quote"] = "不存在的會議"
        check = match_review.Check.model_validate(response)
        records.append((value, check, result(match_review.apply_check, value, check)))
    return records


def compare():
    clocks = [
        "",
        "上午 12:00:00",
        "下午00:59:00",
        "上午24:00:00",
        "上午00:00:00",
        "上午05:30:01",
        "下午13:00:00",
    ]
    times = [
        (s, end, result(netask.csv_minutes, s, allow_end_of_day=end))
        for s in clocks
        for end in (True, False)
    ]
    records = []
    for title in ("巡查 + 0K+100 🦀", "外部,私人", "100%2b完成", "換行\n工務"):
        for clock in clocks:
            row = [""] * 29
            for i, value in {
                0: title,
                1: "2026/11/28",
                2: clock,
                3: "2026/11/28",
                4: "下午06:00:00",
                5: "假",
                14: "假",
                19: "細節%0D%0A第二行",
                20: "高",
            }.items():
                row[i] = value
            records.append((row, result(netask.import_line, row, "12")))
    good_line = next(value for _, (valid, value) in records if valid)
    variants = [
        good_line,
        good_line.replace("Ru12", "Ru13"),
        good_line + "\n",
        good_line.replace("2026-11-28", "2026-11-29", 1),
    ]
    lines = [
        (line, result(calendar_verification.validate_wire, line, "12"))
        for line in variants
    ]
    from examples.official_document_workflow.domain.calendar import match_review

    reviews = compare_reviews()
    install()
    assert match_review.apply_check.__module__ == "native_calendar_evidence"
    for ctx, check, expected in reviews:
        assert result(match_review.apply_check, ctx, check) == expected, (
            ctx,
            check,
            expected,
        )
    print(
        f"{len(reviews)} model-suggested calendar decisions matched the original judgments.",
        flush=True,
    )
    for s, end, want in times:
        assert result(netask.csv_minutes, s, allow_end_of_day=end) == want
    for row, want in records:
        assert result(netask.import_line, row, "12") == want
    for line, want in lines:
        assert result(calendar_verification.validate_wire, line, "12") == want
    print(
        f"{len(times) + len(records) + len(lines)} original/native EIP wire comparisons passed.",
        flush=True,
    )


if __name__ == "__main__":
    compare()
    suites = [
        "tests.test_calendar_deduplication_mechanism",
        "tests.test_eip_calendar_match_review",
        "native_review_batch_contract.NativeReviewBatch",
        "tests.test_eip_shared_revisions",
        "tests.test_eip_calendar_verification",
        "tests.test_eip_automation",
        "tests.test_eip_calendar_projects",
        "tests.test_eip_calendar_attachments",
        "tests.test_eip_attachment_limits",
        "tests.test_eip_calendar_csv",
        "tests.test_eip_calendar_reconciliation",
        "tests.test_eip_calendar_identity",
        "tests.test_calendar_manual_supersession",
        "native_cleanup_contract.NativeCleanupContracts.test_cancellation_during_backup",
        "native_cleanup_contract.NativeCleanupContracts.test_legacy_ledger_rows_and_rollback",
        "native_cleanup_contract.NativeCleanupContracts.test_retained_snapshot_requires_exact_reviewed_fields",
        "native_cleanup_contract.NativeCleanupContracts.test_advance_checks_only_the_ready_managed_record",
        "native_cleanup_contract.NativeCleanupContracts.test_empty_numeric_id_in_readback_keeps_reservation_unknown",
        "native_cleanup_contract.NativeCleanupContracts.test_manual_time_must_be_later_at_source_timestamp_precision",
        "native_cleanup_contract.NativeCleanupContracts.test_cleanup_reads_provenance_without_reloading_backup",
        "native_cleanup_contract.NativeCleanupContracts.test_custom_due_filter_is_respected",
        "native_cleanup_contract.NativeCleanupContracts.test_cancellation_drains_inflight_backup_transaction",
        "native_cleanup_contract.NativeCleanupContracts.test_incomparable_creation_times_abort_even_with_another_candidate",
        "native_cleanup_contract.NativeCleanupContracts.test_large_legacy_attachment_backup_roundtrips_as_bytes",
        "tests.test_eip_connector",
    ]
    sys.path.insert(0, str(ROOT / "rust_codes/tests"))
    from postgres_fixture import postgres

    with postgres() as dsn:
        from unittest.mock import patch

        with patch.dict(os.environ, {"EIP_TEST_DATABASE_URL": dsn}):
            run = unittest.TextTestRunner(verbosity=1).run(
                unittest.defaultTestLoader.loadTestsFromNames(suites)
            )
            ok = run.wasSuccessful() and not run.skipped
    raise SystemExit(0 if ok else 1)
