"""Check cancellation and PG interoperability on native managed-event cleanup."""

import asyncio
import base64
import hashlib
from copy import deepcopy
from functools import wraps
from unittest.mock import AsyncMock, patch

from examples.official_document_workflow.infrastructure.eip.calendar_supersession import (
    reconcile,
)
from tests.test_calendar_manual_supersession import (
    EVENT,
    KEEP,
    USER,
    ManualSupersessionTests,
)


class NativeCleanupContracts(ManualSupersessionTests):
    async def test_cancellation_during_backup(self):
        self.assertEqual(reconcile.__module__, "native_calendar_supersession")
        self.assertTrue(self.history._native_managed_history)
        await self.registered(attachments=True)
        started = asyncio.Event()
        disconnected = asyncio.Event()

        async def download(*_):
            started.set()
            try:
                await asyncio.Future()
            finally:
                disconnected.set()

        self.client.download = AsyncMock(side_effect=download)
        task = asyncio.create_task(self.run_cleanup())
        await asyncio.wait_for(started.wait(), timeout=4)
        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await asyncio.wait_for(task, timeout=4)
        await asyncio.wait_for(disconnected.wait(), timeout=4)
        self.assertEqual(self.deletes, [])
        self.assertEqual(self.row()["state"], "ready")
        self.assertIsNone(self.row()["backup"])
        key = self.journal.key(USER, {"calendar_manual_supersession_v1": EVENT})
        self.assertIsNone(self.journal.status(key))

    async def test_legacy_ledger_rows_and_rollback(self):
        # Native stores use the exact v12 ciphertext that existed before migration.
        old = type(self.history).__bases__[0](self._workflow.store)
        old.begin(USER, self.key)
        old.register(USER, EVENT, self.key, self.line, self.ai, ("old-alias",))
        self.assertEqual(self.history.due(USER), old.due(USER))
        self.assertEqual(self.history.due(USER, []), [])
        self.history.begin(USER, "second-intent")
        with self.assertRaisesRegex(ValueError, "已有建立來源"):
            self.history.register(USER, EVENT, "second-intent", self.line, self.ai)
        self.assertTrue(old.unresolved_creation(USER))
        changed = deepcopy(self.ai)
        changed[0][1] = "fresh-form-for-same-event"
        self.history.advance(USER, changed, self.ai)
        self.history.backup(USER, EVENT, {"retained_id": KEEP})
        self.assertEqual(
            old.store.decode(old.scope(USER, EVENT), self.row()["backup"]),
            {"retained_id": KEEP},
        )
        self.assertEqual(old.due(USER), self.history.due(USER))

    async def test_retained_snapshot_requires_exact_reviewed_fields(self):
        await self.registered()
        matches = self.client.calendar_import_matches

        async def changed(lines):
            value = await matches(lines)
            for candidate in value[0]["review_context"]["candidates"]:
                if candidate["event_id"] == KEEP:
                    candidate["event"]["another_server_field"] = (
                        "not present in the current detail"
                    )
            return value

        self.client.calendar_import_matches = changed
        self.assertEqual(
            await self.run_cleanup(), {"checked": 1, "removed": 0, "needs_review": 1}
        )
        self.assertEqual(self.deletes, [])
        self.assertIsNone(self.row()["backup"])

    async def test_advance_checks_only_the_ready_managed_record(self):
        old = type(self.history).__bases__[0](self._workflow.store)
        for ledger in (old, self.history):
            self.assertIsNone(ledger.advance(USER, [["unmanaged"]], []))
        detail = deepcopy(self.ai)
        detail[0][0] = 42
        old.begin(USER, self.key)
        old.register(USER, "42", self.key, self.line, detail)
        changed = deepcopy(detail)
        changed[0][14] = "updated"
        self.history.advance(USER, detail, changed)
        self.assertEqual(old.due(USER)[0]["value"]["detail"][0][14], "updated")
        self.history.state(USER, "42", "review")
        for ledger in (old, self.history):
            self.assertIsNone(ledger.advance(USER, [[42]], []))

    async def test_empty_numeric_id_in_readback_keeps_reservation_unknown(self):
        await self.registered()

        async def rpc(method, **kwargs):
            rows = await self.rpc(method, **kwargs)
            if method == "List" and self.deletes:
                empty_id = list(rows[-1])
                empty_id[2] = 0
                rows.append(empty_id)
            return rows

        self.client.rpc = AsyncMock(side_effect=rpc)
        with self.assertRaises(ValueError):
            await self.run_cleanup()
        self.assertEqual(self.deletes, [EVENT])
        self.assertEqual(self.row()["state"], "deleting")
        key = self.journal.key(USER, {"calendar_manual_supersession_v1": EVENT})
        self.assertEqual(self.journal.status(key), "unknown")
        await self.run_cleanup()
        self.assertEqual(self.deletes, [EVENT])

    async def test_manual_time_must_be_later_at_source_timestamp_precision(self):
        await self.registered()
        later = "2026-09-10 10:00:00.0010009;2002"
        self.manual[0][0] = later
        self.manual[0][8], self.manual[0][14] = self.ai[0][8], self.ai[0][14]
        del self.details[KEEP]
        self.details[later] = self.manual
        self.assertEqual((await self.run_cleanup())["needs_review"], 1)
        self.assertEqual(self.deletes, [])

    async def test_cleanup_reads_provenance_without_reloading_backup(self):
        await self.registered()
        self.history.backup(USER, EVENT, {"previous": "backup"})
        rows = self.history.ledger.managed_due(USER, None, 20, False)
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0][1:], (None, None))

        with patch.object(self.history, "ledger", wraps=self.history.ledger) as ledger:
            self.assertEqual((await self.run_cleanup())["removed"], 1)
            ledger.managed_due.assert_called_once_with(USER, None, 20, False)
        self.assertEqual(self.deletes, [EVENT])

    async def test_custom_due_filter_is_respected(self):
        await self.registered()
        calls = []

        @wraps(self.history.due)
        def filtered(identity, keys):
            calls.append((identity, keys))
            return []

        self.history.due = filtered
        self.assertEqual((await self.run_cleanup())["checked"], 0)
        self.assertEqual(calls, [(USER, None)])
        self.assertEqual(self.deletes, [])
        self.assertEqual(self.row()["state"], "ready")

    async def test_cancellation_drains_inflight_backup_transaction(self):
        import threading

        await self.registered()
        started, finish = threading.Event(), threading.Event()
        backup = self.history.backup

        def paused(*args):
            started.set()
            if not finish.wait(timeout=4):
                raise AssertionError("backup thread did not resume")
            backup(*args)

        self.history.backup = paused
        task = asyncio.create_task(self.run_cleanup())
        try:
            self.assertTrue(await asyncio.to_thread(started.wait, 4))
            task.cancel()
            await asyncio.sleep(0.04)
            self.assertFalse(
                task.done(), "account lock released while backup transaction is running"
            )
        finally:
            finish.set()
            with self.assertRaises(asyncio.CancelledError):
                await task
        self.assertIsNotNone(self.row()["backup"])
        self.assertEqual(self.row()["state"], "ready")
        self.assertEqual(self.deletes, [])

    async def test_incomparable_creation_times_abort_even_with_another_candidate(self):
        await self.registered()
        offset_id = "2026-09-10T12:00:00+00:00;2003"
        another = deepcopy(self.manual)
        another[0][0] = offset_id
        another[0][8], another[0][14] = self.ai[0][8], self.ai[0][14]
        self.details[offset_id] = another
        with self.assertRaises(TypeError):
            await self.run_cleanup()
        self.assertEqual(self.deletes, [])
        self.assertIsNone(self.row()["backup"])

    async def test_large_legacy_attachment_backup_roundtrips_as_bytes(self):
        await self.registered()
        # Two legal 38 MB attachments yield >128 MiB of v12 Fernet ciphertext.
        # Hex-embedding the backup in a jsonb field exceeded the PostgreSQL limit.
        data = bytes(38_000_000)
        item = {
            "sha256": hashlib.sha256(data).hexdigest(),
            "data_base64": base64.b64encode(data).decode("ascii"),
        }
        del data
        value = {
            "contract": "manual-supersession-v1",
            "removed": self.ai,
            "retained": self.manual,
            "files": [{**item, "name": f"fixture-{n}.pdf"} for n in (1, 2)],
        }
        old = type(self.history).__bases__[0](self._workflow.store)
        old.backup(USER, EVENT, value)
        [record] = self.history.due(USER)
        self.assertIsInstance(record["backup"], bytes)
        self.assertGreater(len(record["backup"]), (1 << 27) - 1)
        self.assertEqual(self.history.due_for_cleanup(USER, None)[0]["event_id"], EVENT)
        self.assertEqual(
            old.store.decode(old.scope(USER, EVENT), record["backup"]), value
        )
