"""Paid results interoperate with earlier workers using real Fernet, PG and locks."""

import asyncio
import importlib
from pathlib import Path
import os
import sys
from tempfile import TemporaryDirectory
from unittest import TestCase

WORKSPACE = Path(__file__).resolve().parents[3]
sys.path[:0] = [
    str(WORKSPACE.parent),
    str(WORKSPACE / "tests"),
    str(WORKSPACE / "crates/eip-workbench/host"),
]
os.environ.setdefault("RUST_EIP_BIN_DIR", str(WORKSPACE / "target/debug"))
from tests.eip_webui import load_application_modules

load_application_modules()
# Importing the canonical Pipe fixture installs its isolated third-party WebUI modules.
importlib.import_module("tests.test_official_document_processor_pipe")
from postgres_fixture import postgres
from native_analysis_registry import Registry
from native_document_runtime import NativeProcessor
from examples.official_document_workflow.runtime import (
    WorkflowSettings,
    WorkflowResources,
)
from examples.official_document_workflow.domain.documents import ProcessingError
from examples.shared.runtime.concurrency import ModelNotStarted


async def check(dsn, key):
    resources = WorkflowResources(WorkflowSettings(dsn, "eip_registry", key))
    with resources.bind():
        pipe = NativeProcessor()
        resources.configure_document_cache(pipe)
        native = pipe.analysis_results
        old = resources.analysis_results
        assert isinstance(native, Registry)
        cases = TestCase()

        async def unexpected():
            raise AssertionError("paid factory replayed")

        async def good():
            return {"判讀": "甲方"}

        for first, second, label in [(old, native, "old"), (native, old, "new")]:
            k = old.key("document-group", label)
            assert (
                await first.aget_or_compute(k, good)
                == await second.aget_or_compute(k, unexpected)
                == await good()
            )
            second.record_use(k, "alice", "job")
            with old.store.db() as db:
                row = db.execute(
                    "SELECT owner,job FROM document_analysis_uses WHERE key=%s", (k,)
                ).fetchone()
                assert tuple(row.values()) == ("alice", "job")
        k = old.key("document-group", "cancel")
        started, finish = asyncio.Event(), asyncio.Event()

        async def slow():
            started.set()
            await finish.wait()
            return await good()

        caller = asyncio.create_task(native.aget_or_compute(k, slow))
        await started.wait()
        waiter = asyncio.create_task(old.aget_or_compute(k, unexpected))
        caller.cancel()
        await asyncio.sleep(0.12)
        assert not caller.done() and not waiter.done()
        finish.set()
        with cases.assertRaises(asyncio.CancelledError):
            await caller
        assert await waiter == await good()

        async def fail():
            raise ValueError("unsure after dispatch")

        k = old.key("document-group", "uncertain")
        with cases.assertRaisesRegex(ValueError, "unsure"):
            await native.aget_or_compute(k, fail)
        for r in (old, native):
            with cases.assertRaisesRegex(ProcessingError, "尚待核對"):
                await asyncio.wait_for(r.aget_or_compute(k, unexpected), 3)

        async def decline():
            raise ModelNotStarted("declined before network")

        k = old.key("document-group", "declined")
        with cases.assertRaises(ModelNotStarted):
            await native.aget_or_compute(k, decline)
        with cases.assertRaisesRegex(ProcessingError, "稍早未完成"):
            await old.aget_or_compute(k, unexpected)
        with old.store.db() as db:
            db.execute(
                "UPDATE document_analysis_results SET expires_at=CURRENT_TIMESTAMP WHERE key=%s",
                (k,),
            )
        assert await native.aget_or_compute(k, good) == await good()
        with old.store.db() as db:
            db.execute(
                "UPDATE document_analysis_results SET payload=%s WHERE key=%s",
                (b"broken", k),
            )
        with cases.assertRaisesRegex(ProcessingError, "未通過驗證"):
            await native.aget_or_compute(k, unexpected)
    print(
        "Cross-version paid reservations, authenticated binding, cancellation, unknown, cooldown and damaged receipts passed."
    )


if __name__ == "__main__":
    with postgres() as dsn, TemporaryDirectory() as temp:
        asyncio.run(check(dsn, Path(temp) / "key"))
