"""Run canonical output-publisher and read-only repair tests using the Rust v12 journal."""

import importlib
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from contextlib import ExitStack
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace

workspace = Path(__file__).resolve().parents[3]
sys.path[:0] = [
    str(workspace.parent),
    str(workspace / "tests"),
    str(workspace / "crates/eip-workbench/host"),
]
os.environ.setdefault("RUST_EIP_BIN_DIR", str(workspace / "target/debug"))
from tests.eip_webui import load_application_modules

load_application_modules()
from tests.test_official_document_processor_pipe import PendingClarificationStore
from examples.official_document_workflow.runtime import (
    WorkflowResources,
    WorkflowSettings,
)
from examples.official_document_workflow.infrastructure.storage.automation_store import (
    AutomationStore,
)
from examples.official_document_workflow.infrastructure.storage.output_receipts import (
    PostgresOutputReceipts,
)
from native_document_runtime import shared_engine, NativeProcessor
from native_pending import connection
from native_receipts import NativeOutputReceipts, install
from postgres_fixture import postgres


def compatibility(dsn, key):
    module = shared_engine()
    install(module)
    cfg = WorkflowSettings(dsn, "eip_receipts", key)
    resources = WorkflowResources(cfg)
    with resources.bind():
        storage = resources.store
        native = resources.outputs
        assert isinstance(native, NativeOutputReceipts)
        assert isinstance(NativeProcessor()._pending.outputs, NativeOutputReceipts)
        assert not isinstance(
            NativeProcessor(pending=PendingClarificationStore())._pending.outputs,
            NativeOutputReceipts,
        )
        original = PostgresOutputReceipts(lambda: storage)

        def create(repo):
            return repo.begin(
                "persisted",
                "alice",
                "report.pdf",
                "checksum",
                "source",
                job="job",
                size=4321,
            )

        with ThreadPoolExecutor(max_workers=8) as pool:
            results = list(pool.map(create, [original, native] * 4))
        assert sum(x[1] for x in results) == 1
        record = results[0][0]
        assert (
            native.get(record.id, "alice") == original.get(record.id, "alice") == record
        )
        assert native.get(record.id, "bob") is None
        try:
            native.begin(record.id, "bob", "wrong", "wrong", "wrong")
        except ValueError as exc:
            assert "ownership" in str(exc)
        else:
            raise AssertionError("foreign writer reserved receipt")
        uncertain = native.mark(record, "unknown")
        assert original.get(record.id, "alice") == uncertain and not create(original)[1]
        assert original.mark(record, "not_written") == uncertain
        old_claim = native.claim_reviews()
        assert not old_claim
        with storage.db() as db:
            db.execute(
                "UPDATE clarification_outputs SET next_review=0 WHERE id='persisted'"
            )
        claim = original.claim_reviews()[0]
        assert native.renew_review(claim)
        resolved = native.resolve_review(claim, "stored")
        assert not original.renew_review(claim)
        assert original.finish_review(resolved, published=True)
        assert native.for_jobs("alice", ["job"]) == original.for_jobs("alice", ["job"])
        assert native.for_jobs("bob", ["job"]) == []
        stored = native.get(record.id, "alice")
        from examples.official_document_workflow.domain.documents import OutputUncertain

        with unittest.TestCase().assertRaises(OutputUncertain):
            native.request_delete(replace(stored, sha256="forged"), "/other")
        assert original.get(record.id, "alice") == stored
        active = original.request_delete(stored, "/storage/owned-report")
        assert native.finish_delete(stored) is None
        deleted = native.finish_delete(active)
        assert original.get(record.id, "alice") == deleted and not create(native)[1]
        assert original.reviews(record.id, "alice") == native.reviews(
            record.id, "alice"
        )
        with storage.db() as db:
            raw = bytes(
                db.execute(
                    "SELECT payload FROM clarification_outputs WHERE id=%s",
                    (record.id,),
                ).fetchone()["payload"]
            )
            assert (
                b"owned-report" not in raw
                and storage.decode("alice", raw)["path"] == "/storage/owned-report"
            )
        print(
            "Mixed original and Rust receipt writers shared one reservation, local key, generation, review lease and deletion state."
        )


def original_cases(dsn):
    modules = [
        importlib.import_module("tests." + name)
        for name in (
            "test_output_receipts_postgres",
            "test_output_repair",
            "test_output_repair_leases",
            "test_output_delivery",
            "test_output_deletion",
            "test_output_review",
            "test_output_verification",
            "test_pending_postgres",
            "test_receipt_operator_cli",
        )
    ]
    cli = importlib.import_module(
        "examples.official_document_workflow.cli.output_receipts"
    )
    pending = importlib.import_module(
        "examples.official_document_workflow.infrastructure.storage.pending"
    )
    original_init = AutomationStore.__init__

    def init(self, key_path, **kw):
        original_init(self, key_path, **kw)
        self._fixture_receipt_key = key_path

    def adapter(factory):
        def ledger():
            backend = factory()
            key = (
                getattr(backend, "_fixture_receipt_key", None)
                or os.environ["EIP_AUTOMATION_KEY_FILE"]
            )
            return connection(
                shared_engine().DocumentRepository,
                backend.dsn,
                backend.schema,
                str(key),
            )

        return NativeOutputReceipts(ledger)

    with ExitStack() as stack:
        stack.enter_context(patch.dict(os.environ, {"EIP_TEST_DATABASE_URL": dsn}))
        stack.enter_context(patch.object(AutomationStore, "__init__", init))
        for mod in [*modules, cli, pending]:
            if hasattr(mod, "PostgresOutputReceipts"):
                stack.enter_context(
                    patch.object(mod, "PostgresOutputReceipts", adapter)
                )
        suite = unittest.TestSuite(
            [unittest.defaultTestLoader.loadTestsFromModule(mod) for mod in modules]
        )
        result = unittest.TextTestRunner(verbosity=1).run(suite)
        assert result.wasSuccessful() and not result.skipped


if __name__ == "__main__":
    with TemporaryDirectory() as directory, postgres() as dsn:
        compatibility(dsn, Path(directory) / "key")
        original_cases(dsn)
