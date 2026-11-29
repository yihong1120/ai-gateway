"""Exercise hourly EIP phase transitions with real native files and scratch PG."""

from __future__ import annotations

from copy import deepcopy
import io
import importlib
from unittest.mock import AsyncMock, patch
from types import SimpleNamespace

from examples.official_document_workflow.application import integration
from native_automatic import NativeAutomaticTask

# Load the repository's isolated file/storage adapter before the document runtime.
importlib.import_module("tests.test_official_document_processor_pipe")
import native_document_runtime


async def check(db, workspace, key_file):
    owner, identity = "alice", "eip-alice"
    generation = db.account(owner)["generation"]
    stored = {}
    pdf = (
        workspace / "crates/document-workflow/tests/fixtures/native.pdf"
    ).read_bytes()
    logs = []
    attachments = [{"name": "document.pdf", "url": "/eip/file/1"}]

    class Adapter:
        async def read(self, operation, *args):
            if operation == "document_detail":
                return {
                    "attachments": attachments.copy(),
                    "fields": [
                        {"label": "發文字號", "value": "EIP001"},
                        {"label": "收文日期", "value": "115年8月13日"},
                    ],
                }
            assert operation == "download" and args == ("/eip/file/1", "document.pdf")
            return io.BytesIO(pdf)

    async def save(owner, payload, name):
        assert owner == "alice" and name == "document.pdf" and payload.read() == pdf
        stored[name] = "webui-source-001"
        return SimpleNamespace(id=stored[name])

    output = {
        "complete": True,
        "files": [{"id": "owned-export"}],
        "csv_ids": [],
        "calendar_ready": False,
    }
    failure = None

    async def analyze(
        owner,
        ids,
        instruction,
        emit,
        *,
        groups,
        date_context,
        calendar_only,
        tracking_reminders,
    ):
        assert owner == "alice" and ids == ["webui-source-001"] and groups == [ids]
        assert (
            date_context.reference_number == "EIP001"
            and date_context.received_date == "2026-08-13"
        )
        assert tracking_reminders
        logs.append((date_context.flow_id, calendar_only))
        if failure:
            raise failure
        return deepcopy(output)

    async def verify(who):
        return who == owner

    allowed = lambda: db.active(owner, generation)

    def make(n):
        doc = {"id": str(n), "folder": "inbox", "date": "2026-11-27 09:00:00"}
        db.discover(owner, identity, [doc])
        task = next(t for t in db.tasks(owner, identity) if t["document_id"] == str(n))
        adapter = Adapter()
        adapter.generation = generation
        worker = NativeAutomaticTask(
            db,
            None,
            owner,
            task,
            adapter,
            {"tracking_reminders_enabled": True},
            allowed,
            verify,
        )
        worker.key_file = key_file
        return worker

    def check_phase(worker, stage):
        row = next(t for t in db.tasks(owner, identity) if t["id"] == worker.task["id"])
        assert row["phase"] == stage and row["payload"] == worker.payload

    with (
        patch.object(native_document_runtime, "store_source", side_effect=save),
        patch.object(native_document_runtime, "process_sources", side_effect=analyze),
        patch.object(
            integration,
            "retained_document_exports",
            AsyncMock(return_value=[{"id": "old"}]),
        ) as retained,
    ):
        w = make(111)
        assert await w.download() and stored == {"document.pdf": "webui-source-001"}
        check_phase(w, "downloaded")
        assert await w.analyze()
        check_phase(w, "converted")
        assert w.payload["output"] == output
        w = make(112)
        assert await w.download()
        failure = integration.DocumentValidationError(
            "review", issue={"reason": "原因", "next_action": "檢視"}
        )
        assert not await w.analyze()
        check_phase(w, "needs_review")
        assert w.payload["notice"].startswith("原因檢視") and "output" not in w.payload
        failure = None
        w = make(113)
        assert await w.download()
        w.payload["relative_date_recheck"] = {
            "revision": "eip-relative-date-estimate-v1",
            "retained_exports": [{"id": "old"}],
            "retained_sha256": {"old": "digest"},
        }
        db.save_task(w.task, "downloaded", w.payload)
        assert not await w.analyze()
        check_phase(w, "needs_review")
        assert retained.await_count == 2 and logs[-1] == ("113", True)
        assert w.payload["output"]["files"] == [{"id": "old"}, {"id": "owned-export"}]
        w = make(114)
        assert await w.download()
        output.update(
            complete=False,
            calendar_ready=True,
            csv_ids=["csv"],
            calendar_pending=["review"],
            errors=["第 1 組：review"],
        )
        assert await w.analyze()
        check_phase(w, "converted")
        w = make(115)
        assert await w.download()
        output.update(calendar_errors=["invalid"])
        assert not await w.analyze()
        check_phase(w, "needs_review")
        attachments.clear()
        w = make(116)
        before = len(logs)
        assert not await w.download()
        check_phase(w, "no_pdf")
        w.payload["no_pdf_recheck_started"] = True
        db.save_task(w.task, "discovered", w.payload)
        assert not await w.download()
        check_phase(w, "no_pdf_final")
        attachments.extend(
            {"name": "document.pdf", "url": f"/eip/file/{n}"} for n in range(11)
        )
        w = make(117)
        assert not await w.download()
        check_phase(w, "needs_review")
        assert w.payload["input_issue"]["attachment_count"] == 11 and before == len(
            logs
        )
    print(
        "Native automatic task passed real PDF, source cache, owner/generation, receipt context, review, retained hash rechecks and partial-calendar checkpoints."
    )


async def check_round(db, journal, workspace, key_file):
    from native_automatic import NativeAutomaticAccount
    from examples.shared.runtime.concurrency import OwnerSlots

    who = "round-user"
    db.bind(who, "round-eip", "fixture-login", "fixture-pass")
    generation = db.account(who)["generation"]
    body = (
        workspace / "crates/document-workflow/tests/fixtures/native.pdf"
    ).read_bytes()
    old = {"id": "400", "folder": "inbox", "date": "2001-02-03 04:05:06"}
    db.discover(who, "round-eip", [old])
    doc = {
        "id": "420",
        "subject": "fixture",
        "folder": "inbox",
        "date": "2001-02-03 04:05:06",
    }

    class Adapter:
        user_id = "round-eip"

        async def login(self, account, password):
            assert (account, password) == ("fixture-login", "fixture-pass")

        async def close(self):
            pass

        async def automatic_documents(self, cutoff):
            return [doc]

        async def document_detail(self, document, folder):
            assert (document, folder) == ("420", "inbox")
            return {
                "fields": [],
                "attachments": [{"name": "letter.pdf", "url": "/fo/420"}],
            }

        async def download(self, url, name):
            assert (url, name) == ("/fo/420", "letter.pdf")
            return io.BytesIO(body)

        async def calendar_import_matches(self, events):
            assert events == []
            return {}

    called = []

    async def source(owner, payload, name):
        assert owner == who and payload.read() == body
        return SimpleNamespace(id="round-file")

    async def analyze(owner, ids, instruction, emit, **kwargs):
        assert (
            owner == who
            and ids == ["round-file"]
            and kwargs["date_context"].flow_id == "420"
        )
        called.append(ids)
        return {
            "complete": True,
            "status": "done",
            "files": [],
            "csv_ids": [],
            "calendar_ready": False,
        }

    async def enabled(owner):
        return owner == who

    runner = NativeAutomaticAccount(
        db, journal, OwnerSlots(2), factory=Adapter, verify=enabled
    )
    runner.key_file = key_file
    with (
        patch.object(native_document_runtime, "store_source", side_effect=source),
        patch.object(native_document_runtime, "process_sources", side_effect=analyze),
    ):
        await runner.run(who, generation)
        history = {x["document_id"]: x for x in db.tasks(who, "round-eip")}
        assert (
            history["400"]["phase"] == "outside_scope"
            and history["420"]["phase"] == "done"
        ), history
        assert history["420"]["payload"]["source_ids"] == ["round-file"]
        assert "本輪完成 1 份" in db.account(who)["message"]
        await runner.run(who, generation)
        assert len(called) == 1
    print(
        "Full hourly account run verified native discovery batch, stale-inbox denial, encrypted native task checkpoints, successful completion and rerun without paid replay."
    )
