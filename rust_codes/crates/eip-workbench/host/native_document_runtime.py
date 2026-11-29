"""Bind the Rust source and Word engines to the verified WebUI document workflow."""

from __future__ import annotations

import asyncio
from dataclasses import dataclass
from functools import lru_cache
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from examples.official_document_workflow.adapters.webui import LegacyPipeOperations
from examples.official_document_workflow.application import integration
from examples.official_document_workflow.domain.documents import (
    CloudExtractionError,
    CloudSemanticSource,
    DocumentDate,
    OfficialDocument,
    OcrLayoutBlock,
    OcrLayoutPage,
    ProcessingError,
)
from examples.official_document_workflow.services.clarifications import (
    CalendarClarifications,
)
from examples.official_document_workflow.services.exports import (
    DocumentExports,
    validate_word_payload,
)
from examples.official_document_workflow.services.ocr import (
    DocumentOCR,
    validate_native_source,
)
from examples.official_document_workflow.services.processor import DocumentProcessor
from examples.official_document_workflow.services.rendering import DocumentRendering
from examples.official_document_workflow.services.values import DocumentValues
from examples.shared.runtime.concurrency import run_ocr


def binary(name):
    directory = os.getenv("RUST_EIP_BIN_DIR")
    path = Path(directory, name) if directory else shutil.which(name)
    if not path:
        raise ProcessingError("找不到公文處理程式，請檢查安裝設定。")
    return Path(path).resolve(strict=True)


@lru_cache(maxsize=16)
def binary_digest(path, device, inode, size, modified):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


@lru_cache(maxsize=1)
def shared_engine():
    explicit = os.environ.get("RUST_EIP_DOCUMENT_LIBRARY")
    if explicit:
        path = Path(explicit)
    else:
        directory = os.environ.get("RUST_EIP_BIN_DIR")
        executable = shutil.which("verify-grounded-document")
        if not directory and not executable:
            return None
        path = (
            Path(directory) if directory else Path(executable).parent
        ) / "libdocument_workflow.so"
        if not path.is_file():
            return None
    # Cargo also emits a cdylib for CLI-only builds, without the Python feature.
    try:
        spec = importlib.util.spec_from_file_location("_gateway_document", path)
        if spec is None or spec.loader is None:
            raise ImportError("invalid document library")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    except ImportError as exc:
        if not explicit and "PyInit__gateway_document" in str(exc):
            return None
        raise ProcessingError("無法載入公文處理程式，請檢查安裝設定。") from exc
    return module


def engine_identity(name):
    engine = shared_engine()
    path = Path(engine.__file__) if engine is not None else binary(name)
    stamp = path.stat()
    return binary_digest(
        path, stamp.st_dev, stamp.st_ino, stamp.st_size, stamp.st_mtime_ns
    )


def options(valves):
    return {
        "paddle_url": valves.paddleocr_vl_base_url,
        "max_pdf_size_mb": valves.max_pdf_size_mb,
        "max_pdf_pages": valves.max_pdf_pages,
        "ocr_chunk_pages": valves.ocr_chunk_pages,
        "max_ocr_pages": valves.max_ocr_pages,
        "max_new_tokens": valves.paddleocr_vl_max_new_tokens,
        "timeout_seconds": valves.paddleocr_vl_timeout_seconds,
        "max_source_chars": valves.cloud_ocr_text_max_input_characters,
        "large_sources": valves.eip_large_sources,
    }


def cli_settings(valves):
    fields = options(valves)
    large = fields.pop("large_sources")
    args = []
    for key, value in fields.items():
        args.extend(("--" + key.replace("_", "-"), str(value)))
    if large:
        args.append("--eip-large-sources")
    return args


def execute(name, *args, input_bytes=None):
    try:
        result = subprocess.run(
            [binary(name), *args],
            stdin=subprocess.DEVNULL if input_bytes is None else None,
            input=input_bytes,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            check=True,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        raise ProcessingError("本機公文轉換失敗，請檢查來源與處理設定。") from exc
    return result.stdout


def call_native(function, *args):
    try:
        return function(*args)
    except ValueError as exc:
        raise ProcessingError("本機公文轉換失敗，請檢查來源與處理設定。") from exc


def read_document(source_path, valves):
    engine = shared_engine()
    if engine is not None:
        return json.loads(
            call_native(
                engine.read_source, str(source_path), json.dumps(options(valves))
            )
        )
    return json.loads(
        execute("read-document-source", source_path, *cli_settings(valves))
    )


def read_layout(source_path, valves, *, spotting=False):
    engine = shared_engine()
    if engine is not None:
        return json.loads(
            call_native(
                engine.read_layout,
                str(source_path),
                json.dumps(options(valves)),
                spotting,
            )
        )
    flags = ["--spotting"] if spotting else []
    return json.loads(
        execute("read-document-layout", source_path, *flags, *cli_settings(valves))
    )


def editable_word(source_path, valves, *, spotting=False, selected=None):
    engine = shared_engine()
    pages = json.dumps(selected, ensure_ascii=False) if selected is not None else None
    if engine is not None:
        payload = call_native(
            engine.render_word,
            str(source_path),
            json.dumps(options(valves)),
            spotting,
            pages,
        )
    else:
        flags = ["--spotting"] if spotting else []
        if pages is not None:
            flags = ["--layout-stdin"]
        with tempfile.TemporaryDirectory(prefix="eip-word-") as directory:
            path = Path(directory, "output.docx")
            execute(
                "render-document-word",
                source_path,
                path,
                *flags,
                *cli_settings(valves),
                input_bytes=pages.encode() if pages is not None else None,
            )
            payload = path.read_bytes()
    validate_word_payload(payload)
    return payload


class NativeValues(DocumentValues):
    @classmethod
    def cloud_document_from_payload(
        cls,
        document_payload,
        source_text,
        model,
        *,
        extraction_source=None,
        validate_calendar_description=True,
    ):
        request = {
            "document": document_payload,
            "source": source_text,
            "model": model,
            "extraction_source": extraction_source,
            "validate_calendar_description": validate_calendar_description,
        }
        raw = json.dumps(request, ensure_ascii=False)
        engine = shared_engine()
        if engine is not None:
            reply = json.loads(call_native(engine.verify_document, raw))
        else:
            reply = json.loads(
                execute("verify-grounded-document", input_bytes=raw.encode())
            )
        if "validation_error" in reply:
            raise CloudExtractionError(reply["validation_error"])
        reply = reply["document"]
        reply["issued"] = DocumentDate(**reply["issued"])
        reply["filename_keywords"] = tuple(reply["filename_keywords"])
        return OfficialDocument(**reply)


@dataclass(frozen=True)
class NativePage(OcrLayoutPage):
    poppler_text: bool = False


def typed_pages(pages):
    return tuple(
        NativePage(
            page["width"],
            page["height"],
            tuple(
                OcrLayoutBlock(line["text"], tuple(line["bbox"]))
                for line in page["lines"]
            ),
            page["poppler_text"],
        )
        for page in pages
    )


class NativeRendering(DocumentRendering):
    def __init__(self, request):
        self.request = request

    def native_pdf_layout_pages(self, source_path):
        return typed_pages(read_layout(source_path, self.request.settings))


class NativeOcr(DocumentOCR):
    def content_identity(self):
        return (*super().content_identity(), engine_identity("read-document-source"))

    def paddleocr_vl_spotting_response(self, source_path):
        pages = read_layout(source_path, self.valves, spotting=True)
        return {"native_pages": pages}

    @classmethod
    def paddleocr_vl_spotting_pages(cls, response_body, *, allow_empty=False):
        if "native_pages" not in response_body:
            return super().paddleocr_vl_spotting_pages(
                response_body, allow_empty=allow_empty
            )
        pages = typed_pages(response_body["native_pages"])
        if not allow_empty and not any(page.blocks for page in pages):
            raise ProcessingError("文件沒有可定位的可編輯文字區塊。")
        return pages

    async def ocr_context(self, source_path):
        result = await run_ocr(read_document, source_path, self.valves)
        validate_native_source(result)
        if result.get("kind") not in {"paddle_layout_ocr", "native_pdf_text"}:
            raise ProcessingError("公文原文判讀依據格式不符。")
        # EIP uses this flag exclusively to decide whether Word needs physical spotting.
        return (0,) if result["kind"] == "paddle_layout_ocr" else (), result

    def semantic_source(self, source_path, scan_page_indices, paddle_response):
        return CloudSemanticSource(
            paddle_response["text"],
            paddle_response["kind"],
            frozenset(paddle_response["structural_lines"]),
        )


class NativeExports(DocumentExports):
    def render_word(self, source_path, response_body, *, layout_pages=None):
        if layout_pages is None and response_body is not None:
            layout_pages = self.ocr.paddleocr_vl_spotting_pages(
                response_body, allow_empty=True
            )
        pages = None
        if layout_pages is not None:
            pages = [
                {
                    "width": p.width,
                    "height": p.height,
                    "poppler_text": getattr(p, "poppler_text", False),
                    "lines": [
                        {"text": b.text, "bbox": b.bbox}
                        for b in p.blocks
                        if b.label not in {"aside_text", "paragraph_title"}
                    ],
                }
                for p in layout_pages
            ]
        return editable_word(source_path, self.valves, selected=pages)

    async def cached_word_payload(self, source_path, render, *, mode):
        revision = (
            "rust-word",
            engine_identity("render-document-word"),
            engine_identity("read-document-layout"),
            mode,
        )
        return await super().cached_word_payload(source_path, render, mode=revision)

    async def word_payload(
        self, source_path, *, spotting_required=True, load_word_document=None
    ):
        if load_word_document is not None:
            return await load_word_document()

        def convert():
            return editable_word(source_path, self.valves, spotting=spotting_required)

        async def render():
            return await (
                run_ocr(convert) if spotting_required else asyncio.to_thread(convert)
            )

        mode = "spotting" if spotting_required else "native"
        return await self.cached_word_payload(source_path, render, mode=mode)


class NativeProcessor(LegacyPipeOperations, DocumentProcessor):
    def __init__(self, *, pending=None, content_cache=None, evidence_cache=None):
        if pending is None:
            store = getattr(shared_engine(), "DocumentContinuations", None)
            if store is not None:
                from native_pending import NativeClarifications

                pending = NativeClarifications(store)
        super().__init__(
            pending=pending, content_cache=content_cache, evidence_cache=evidence_cache
        )

    @DocumentProcessor.analysis_results.setter
    def analysis_results(self, registry):
        from native_analysis_registry import bind

        self._request.analysis_results = bind(registry, shared_engine())

    def _install_services(self):
        super()._install_services()
        self.rendering = NativeRendering(self._request)
        self.values = NativeValues()
        self.parser.values = self.values
        model = getattr(shared_engine(), "DocumentModelRequest", None)
        if model is not None:
            from native_model import NativeModelTransport

            self.transport = NativeModelTransport(
                self._request, self.parser, self.transport.emit_status, model
            )
        self.ocr = NativeOcr(self._request)
        engine = shared_engine()
        if engine is not None:
            from native_dates import install as install_dates
            from native_reminders import install as install_reminders

            install_dates(engine)
            install_reminders(engine)
            if hasattr(engine, "CalendarSemanticReview"):
                from native_semantic_review import install as install_semantic_review

                install_semantic_review(engine)
        if engine is not None and hasattr(engine, "verify_upload_groups"):
            from native_source_groups import NativeSources, install_grouping

            install_grouping()
            self.sources = NativeSources(self._request, self.ocr, engine)
        else:
            self.sources.ocr = self.ocr
        self.exports = NativeExports(
            self._request, self.ocr, self.sources, self.rendering
        )
        self.clarifications = CalendarClarifications(
            self._request,
            self.exports,
            self.values,
            self.transport,
            self._pending,
        )

    async def process(
        self,
        body,
        __user__=None,
        __files__=None,
        __request__=None,
        __event_emitter__=None,
        __chat_id__=None,
        __task__=None,
        __metadata__=None,
    ):
        if (
            __metadata__ is not None
            and not __task__
            and hasattr(getattr(self.sources, "engine", None), "DocumentUploadQueue")
        ):
            from native_source_groups import submit

            return await submit(self, __user__, __metadata__, __event_emitter__)
        return await super().process(
            body,
            __user__,
            __files__,
            __request__,
            __event_emitter__,
            __chat_id__,
            __task__,
            __metadata__,
        )


async def configured():
    name = "official_document_processor"
    function = await integration.Functions.get_function_by_id(name)
    if not function or not function.is_active:
        raise ValueError("公文處理 Function 尚未啟用。")
    saved = await integration.Functions.get_function_valves_by_id(name)
    processor = NativeProcessor()
    processor.valves = processor.Valves(**(saved or {})).model_copy(
        update={"eip_large_sources": True}
    )
    return processor


async def store_source(owner, payload, name):
    # Rust has already normalized the original attachment to PDF. The host
    # independently checks the signature and delivers it under the file owner's ACL.
    if Path(name).suffix.lower() != ".pdf":
        raise ValueError("正規化附件不是 PDF。")
    pdf, name = await integration.office_input.to_pdf(payload, name)
    try:
        processor = await configured()
        return await processor.exports.store_output(
            user_id=owner,
            payload=pdf,
            display_name=Path(name).name,
            content_type="application/pdf",
            source_file_id="",
            kind="eip_source",
        )
    finally:
        if pdf is not payload:
            pdf.close()


async def process_sources(
    owner,
    ids,
    instruction,
    emit,
    *,
    groups,
    date_context=None,
    calendar_only=False,
    tracking_reminders=False,
):
    processor = await configured()
    processor._usage_owner = owner
    if date_context is not None and not isinstance(
        date_context, integration.ReceiptContext
    ):
        raise ValueError("EIP 收文日期來源格式不符。")
    processor._eip_receipt_context = date_context
    processor._eip_calendar_only = calendar_only
    processor._eip_tracking_reminders = tracking_reminders is True
    if processor.valves.document_analysis_cache_enabled:
        processor._eip_processing_cache = integration.ProcessingCache(
            await integration.run_sync(integration.store), owner
        )
        await integration.run_sync(
            integration.current_resources().configure_document_cache, processor
        )
    try:
        from native_source_groups import NativeSources, process_with_team

        run = (
            process_with_team
            if isinstance(processor.sources, NativeSources)
            else integration.process_with_team
        )
        return await run(processor, owner, ids, groups, instruction, emit)
    except integration.ContentValidationError as exc:
        raise integration.DocumentValidationError(
            exc.describe(), issue=exc.as_issue()
        ) from exc
    except integration.module.CloudExtractionError as exc:
        raise integration.DocumentValidationError(
            "公文欄位或原文依據未通過驗證，請人工確認。"
        ) from exc
