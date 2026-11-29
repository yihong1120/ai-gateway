"""Run the WebUI manual-job binding with real local Rust engines and a model fixture."""

from __future__ import annotations
import asyncio
import argparse
from contextlib import ExitStack
from copy import copy
import io
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

import docx
import pymupdf

workspace = Path(__file__).resolve().parents[3]
sys.path[:0] = [
    str(workspace.parent),
    str(Path(__file__).resolve().parents[1] / "host"),
]
os.environ["RUST_EIP_BIN_DIR"] = str(workspace / "target/debug")
from tests.eip_webui import load_application_modules

load_application_modules()
from tests.test_official_document_processor_pipe import PendingClarificationStore
from examples.official_document_workflow.domain.workflow import JobPlan
from examples.official_document_workflow.services import sources
from native_document_runtime import NativeProcessor, NativeValues, process_sources
import native_document_runtime as runtime


async def run(root):
    path = root / "058973fd79ea445a9a3e_dc2a7b"
    pdf = pymupdf.open()
    page = pdf.new_page()
    for i, line in enumerate(
        ("Issued 2026-08-13", "REF-803", "Bridge inspection report")
    ):
        page.insert_text((55, 70 + i * 25), line)
    pdf.save(path)
    pdf.close()
    expected = {
        "calendar_contract_version": 2,
        "primary_source_id": "S1",
        "read_source_ids": ["S1"],
        "group_status": "related",
        "document": {
            "issued_date": "2026-08-13",
            "reference_number": "REF-803",
            "subject": "Bridge inspection report",
            "evidence": {
                "issued_date": "Issued 2026-08-13",
                "reference_number": "REF-803",
                "subject": "Bridge inspection report",
            },
        },
        "events": [],
    }
    item = SimpleNamespace(
        id="saved-source",
        user_id="alice",
        filename="letter.pdf",
        path=str(path),
        meta={},
    )

    async def get(fid, owner):
        return item if (fid, owner) == (item.id, item.user_id) else None

    outputs = {}

    async def save(*, user_id, payload, display_name, kind, **metadata):
        assert user_id == "alice" and metadata["source_file_id"] == item.id
        assert metadata["extra_metadata"]["eip_group_source_ids"] == [item.id]
        outputs[kind] = payload
        return SimpleNamespace(id="stored-" + kind, filename=display_name)

    processor = NativeProcessor(pending=PendingClarificationStore())
    processor.valves = processor.valves.model_copy(
        update={"document_analysis_cache_enabled": False}
    )
    processor.plan_current_user_request = AsyncMock(
        return_value=JobPlan(outputs={"calendar_csv": False})
    )

    async def analyze(source, **_):
        assert processor._usage_owner == "alice" and all(
            t in source.text for t in ("Issued 2026-08-13", "Bridge inspection report")
        )
        return expected

    processor.analyze_text = AsyncMock(side_effect=analyze)
    processor.store_output = AsyncMock(side_effect=save)
    clone = copy(processor)
    assert isinstance(clone.values, NativeValues) and clone.exports.ocr is clone.ocr
    assert (
        clone.ocr is not processor.ocr and clone.clarifications.exports is clone.exports
    )
    with (
        patch.object(sources, "Files", SimpleNamespace(get_file_by_id_and_user_id=get)),
        patch.object(sources, "Storage", SimpleNamespace(get_file=lambda path: path)),
        patch.object(runtime, "configured", AsyncMock(return_value=processor)),
    ):
        result = await process_sources("alice", [item.id], "", None, groups=[[item.id]])
        assert result["status"] == "done", result
        assert outputs["document_pdf"] == path.read_bytes()
        word = docx.Document(io.BytesIO(outputs["document_docx"]))
        assert "Bridge inspection report" in word.element.xml
        assert processor.analyze_text.await_count == 2
        assert result["orchestration"]["agents"][-1]["repair_history"] == [
            {"attempt": 1, "code": "event_completeness_check"}
        ]
        try:
            await process_sources("bob", [item.id], "", None, groups=[[item.id]])
        except ValueError:
            pass
        else:
            raise AssertionError("foreign source accepted")
        assert processor.analyze_text.await_count == 2
    from official_document_processor_pipe import Pipe

    upload = Pipe(pending=PendingClarificationStore())
    upload.valves = upload.valves.model_copy(
        update={
            "document_analysis_cache_enabled": False,
            "calendar_ai_preparation_reminders": False,
        }
    )
    grouping = {
        "groups": [
            {
                "reference_number": "REF-803",
                "main_pages": ["S1:P1"],
                "attachments": [],
                "related_reference_numbers": [],
                "unread_source_ids": [],
            }
        ],
        "attachment_names": [],
        "unassigned_source_ids": [],
    }
    batch = {
        "grouping": grouping,
        "analysis": {"groups": [{"reference_number": "REF-803", "analysis": expected}]},
    }
    upload.analyze_text = AsyncMock(side_effect=[batch, expected, expected])
    upload.store_output = AsyncMock(side_effect=save)
    outputs.clear()
    with (
        patch.object(sources, "Files", SimpleNamespace(get_file_by_id_and_user_id=get)),
        patch.object(sources, "Storage", SimpleNamespace(get_file=lambda path: path)),
    ):
        aux = await upload.pipe(
            {"messages": []}, __task__="title_generation", __user__={"id": "alice"}
        )
        assert "title" in aux and upload.analyze_text.await_count == 0
        answer = await upload.pipe(
            {"messages": []}, __files__=[{"id": item.id}], __user__={"id": "alice"}
        )
        assert "document_docx" in outputs, answer
        assert (
            "Bridge inspection report"
            in docx.Document(io.BytesIO(outputs["document_docx"])).element.xml
        )
        assert outputs["document_pdf"] == path.read_bytes()
    print(
        "Uploaded PDF passed the installable WebUI Pipe entry, grouped source validation and positioned editable Word."
    )

    class Functions:
        async def get_function_by_id(self, name):
            assert name == "official_document_processor"
            return SimpleNamespace(is_active=True)

        async def get_function_valves_by_id(self, name):
            return {"document_analysis_cache_enabled": False, "max_pdf_pages": 51}

    with patch.object(runtime.integration, "Functions", Functions()):
        configured = await runtime.configured()
        assert (
            isinstance(configured, NativeProcessor)
            and configured.valves.eip_large_sources
            and configured.valves.max_pdf_pages == 51
        )
    print(
        "Manual EIP pipeline passed with native source, grounded analysis and editable Word; foreign file denied before model invocation."
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--engine", choices=["library", "cli"], default="library")
    engine = parser.parse_args().engine
    with ExitStack() as stack:
        if engine == "library":
            assert runtime.shared_engine() is not None, (
                "build document-workflow with its python feature"
            )
            stack.enter_context(
                patch.object(
                    runtime,
                    "execute",
                    side_effect=AssertionError("unexpected CLI fallback"),
                )
            )
        else:
            stack.enter_context(
                patch.object(runtime, "shared_engine", return_value=None)
            )
        asyncio.run(run(Path(stack.enter_context(TemporaryDirectory()))))
    print(
        f"Verified the {engine} runtime with an opaque owner-scoped file storage path."
    )
