"""Resume a Python-era encrypted reminder in the normal native WebUI Pipe."""

import csv
import io
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

from examples.official_document_workflow.application.pending import (
    PendingClarificationScope,
)
from examples.official_document_workflow.infrastructure.storage.pending import (
    PostgresClarifications,
)
from examples.official_document_workflow.runtime import (
    WorkflowResources,
    WorkflowSettings,
)
from tests.test_official_document_processor_pipe import (
    PendingCalendarClarificationPipeTests,
    PIPE_MODULE,
)
from examples.official_document_workflow.services import clarifications
from native_pending import NativeClarifications
from native_receipts import NativeOutputReceipts
from official_document_processor_pipe import Pipe


async def verify(dsn, key):
    resources = WorkflowResources(
        WorkflowSettings(dsn=dsn, schema="eip_contract", key=key)
    )
    with resources.bind():
        reference = PendingCalendarClarificationPipeTests()
        reference.setUp()
        payload, file = reference._pending_payload()
        scope = PendingClarificationScope("user", "chat")
        other = PendingClarificationScope("other", "chat")
        fingerprint = reference.pipe._attachment_fingerprint((file,))
        old = PostgresClarifications(resources.store)
        record = old.put(
            scope, attachment_fingerprint=fingerprint, payload=payload, ttl_seconds=60
        )
        workflow = Pipe()
        assert clarifications.apply_calendar_operations.__module__ == "native_reminders"
        assert (
            workflow.clarifications._pending_deadline_options.__module__
            == "native_reminders"
        )
        db = workflow.clarifications.pending
        assert isinstance(workflow.exports.delivery.receipts, NativeOutputReceipts)
        assert (
            isinstance(db, NativeClarifications)
            and db.get(scope) == record
            and db.get(other) is None
        )
        claimed = db.claim(
            scope,
            attachment_fingerprint=fingerprint,
            expected_generation=record.generation,
        )
        assert claimed and old.review(scope) == claimed and db.get(scope) is None
        assert db.restore(claimed) and old.get(scope).expires_at == record.expires_at
        assert db.claim(scope, attachment_fingerprint="stale") is None
        workflow._resolve_pending_reminder_choice = AsyncMock(
            return_value=PIPE_MODULE.PendingReminderResolution(
                decision="all_verified_deadlines",
                selected_deadline_index=None,
                clarification=None,
            )
        )

        async def write(spec):
            return SimpleNamespace(id=spec.id)

        workflow.exports.delivery.writer = AsyncMock(side_effect=write)
        workflow.exports.store_output = AsyncMock(wraps=workflow.exports.store_output)

        async def read(id, owner):
            return file if owner == "user" and id == file.id else None

        with patch.object(
            clarifications.Files,
            "get_file_by_id_and_user_id",
            AsyncMock(side_effect=read),
            create=True,
        ):
            response = await workflow.pipe(
                {"messages": [{"role": "user", "content": "全部都加"}]},
                __chat_id__=scope.chat_id,
                __user__={"id": scope.user_id},
            )
            assert "更新後行事曆 CSV" in response, response
            assert old.get(scope) is None and old.review(scope) is None
            output = workflow.exports.store_output.await_args.kwargs
            published = resources.outputs.get(output["output_id"], scope.user_id)
            assert (
                published.state == "stored"
                and published.kind == "calendar_csv_pending_reminder"
            )
            assert "/api/v1/files/" + output["output_id"] + "/content" in response
            assert (
                len(
                    list(
                        csv.DictReader(
                            io.StringIO(output["payload"].decode("utf-8-sig"))
                        )
                    )
                )
                == 4
            )
            again = await workflow.pipe(
                {"messages": [{"role": "user", "content": "全部都加"}]},
                __chat_id__=scope.chat_id,
                __user__={"id": scope.user_id},
            )
            assert (
                "更新後行事曆 CSV" not in again
                and workflow.exports.delivery.writer.await_count == 1
            )
            previous = db.put(
                other,
                attachment_fingerprint=fingerprint,
                payload=payload,
                ttl_seconds=60,
            )
            assert old.get(other) == previous
            refused = await workflow.pipe(
                {"messages": []},
                __chat_id__=other.chat_id,
                __user__={"id": other.user_id},
            )
            assert "不再屬於目前帳號" in refused and old.get(other) is None
        print(
            "Native WebUI Pipe resumed an encrypted Python reminder, checked owner, restored expiry, published one four-row CSV and rejected foreign source access."
        )
