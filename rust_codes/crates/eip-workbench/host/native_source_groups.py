"""Bind owner-scoped WebUI I/O and OCR presentation to the native admission/group verifier."""

from contextlib import ExitStack
from functools import lru_cache, partial
import json
from pathlib import Path

from examples.official_document_workflow.application import (
    background_upload,
    group_processing,
    multi_agent,
    upload_batch,
)
from examples.official_document_workflow.application.group_processing import (
    metadata_text,
)
from examples.official_document_workflow.domain.documents import ProcessingError
from examples.official_document_workflow.services import sources


class NativeSources(sources.DocumentSources):
    def __init__(self, request, ocr, engine):
        super().__init__(request, ocr)
        self.engine = engine

    def _source_file_kind(self, file):
        meta = file.meta if isinstance(file.meta, dict) else {}
        return self.engine.document_source_kind(
            Path(str(file.filename)).suffix.lower(),
            str(meta.get("content_type") or "").lower(),
        )

    async def owned_sources(self, attachments, user_id):
        candidates = self.engine.document_attachment_ids(
            [
                item["id"]
                for item in attachments or ()
                if isinstance(item, dict)
                and item.get("type", "file") == "file"
                and isinstance(item.get("id"), str)
            ]
        )
        owned = []
        for key in candidates:
            file = await sources.Files.get_file_by_id_and_user_id(key, user_id)
            if file is not None and (file.id, file.user_id) == (key, user_id):
                owned.append(file)
        try:
            kind, selected = self.engine.admit_document_sources(
                [self._source_file_kind(file) for file in owned],
                self.valves.max_batch_pdf_count,
                min(self.valves.max_image_count, self.valves.max_ocr_pages),
            )
        except ValueError as exc:
            raise ProcessingError(str(exc)) from exc
        from native_inputs import collation_name

        selected_files = [owned[i] for i in selected]
        order = self.engine.natural_source_order(
            [collation_name(file) for file in selected_files]
        )
        return kind, tuple(selected_files[i] for i in order)

    async def prepare_owned_source_documents(self, kind, files):
        from native_inputs import prepare

        return await prepare(self, kind, files)


def verified_groups(pipe, payload, sources_by_id, unread):
    # WebUI retains the exact public Pydantic schema and its model-repair diagnostics.
    parsed = upload_batch.AttachmentGroups.model_validate(payload)
    inputs = [
        (sid, s.text.splitlines(), s.structural_lines)
        for sid, s in sources_by_id.items()
    ]
    result = json.loads(
        pipe.sources.engine.verify_upload_groups(
            parsed.model_dump_json(),
            inputs,
            set(unread),
            partial(metadata_text, pipe),
        )
    )
    grouping = upload_batch.AttachmentGroups.model_validate(result["grouping"])
    for group, context in zip(grouping.groups, result["contexts"], strict=True):
        group._native_source_context = context
    return grouping


def scoped_context(group, members, sources_by_id):
    context = group._native_source_context
    selected = {
        sid: upload_batch.source_slice(sources_by_id[sid], spans)
        for sid, spans in context["selected"]
    }
    return [members[sid] for sid in selected], selected, context["focus"]


def group_document(pipe, payload, sources_by_id, *, document_source=None):
    header = {
        key: payload.get(key)
        for key in (
            "calendar_contract_version",
            "read_source_ids",
            "group_status",
            "primary_source_id",
            "document",
        )
    }
    primary, prepared = pipe.sources.engine.group_analysis_document(
        json.dumps(header, ensure_ascii=False),
        set(sources_by_id),
        partial(metadata_text, pipe),
    )
    source = document_source if document_source is not None else sources_by_id[primary]
    document = pipe.cloud_document_from_payload(
        json.loads(prepared),
        metadata_text(pipe, source.text),
        pipe.valves.cloud_ocr_text_model,
        extraction_source="EIP 同一簽核附件組判讀",
        validate_calendar_description=False,
    )
    return primary, document


def install_grouping():
    # UploadBatch calls free functions. Dispatch only for this processor's sources
    # and the corresponding verified Pydantic group. Concurrent stock Pipes retain
    # their handlers and no request temporarily changes a process-global function.
    if getattr(upload_batch.validate_groups, "_native_source_groups", False):
        return
    stock_validate, stock_context = (
        upload_batch.validate_groups,
        upload_batch.group_context,
    )

    def validate(pipe, payload, sources_by_id, unread):
        if isinstance(getattr(pipe, "sources", None), NativeSources):
            return verified_groups(pipe, payload, sources_by_id, unread)
        return stock_validate(pipe, payload, sources_by_id, unread)

    def context(group, groups, members, sources_by_id):
        if hasattr(group, "_native_source_context"):
            return scoped_context(group, members, sources_by_id)
        return stock_context(group, groups, members, sources_by_id)

    stock_document = group_processing.parse_group_document

    def document(pipe, payload, sources_by_id, *, document_source=None):
        parse = (
            group_document
            if isinstance(getattr(pipe, "sources", None), NativeSources)
            else stock_document
        )
        return parse(pipe, payload, sources_by_id, document_source=document_source)

    multi_agent.parse_group_document = group_processing.parse_group_document = document
    validate._native_source_groups = True
    upload_batch.validate_groups, upload_batch.group_context = validate, context


async def process_with_team(pipe, owner, ids, groups, instruction, emitter):
    engine = pipe.sources.engine
    engine.check_document_selection(ids, groups, multi_agent.MAX_EIP_ATTACHMENTS)
    kind, files = await pipe.owned_sources([{"id": key} for key in ids], owner)
    engine.check_prepared_documents(ids, [file.id for file in files])
    prepared = await pipe.prepare_owned_source_documents(kind, files)
    with ExitStack() as cleanup:
        for source in prepared:
            cleanup.callback(source.cleanup)
        engine.check_prepared_documents(ids, [p.source_file.id for p in prepared])
        cleanup.enter_context(multi_agent.tracing_context(enabled=False))
        return await multi_agent.BatchWorkflow(
            pipe, owner, ids, groups, prepared, emitter, instruction
        ).run()


@lru_cache(maxsize=4)
def queue_for(implementation, dsn, schema):
    return implementation(dsn, schema)


async def submit(pipe, user, metadata, emitter):
    owner = (await background_upload.verified_user((user or {}).get("id")))["id"]
    chat_id, request_id = metadata.get("chat_id"), metadata.get("message_id")
    if not chat_id or not request_id:
        raise background_upload.DocumentInputError("請在已儲存的聊天室提交公文工作。")
    chats = background_upload._webui_chats.attribute("Chats")
    chat = await chats.get_chat_by_id_and_user_id(chat_id, owner)
    if not chat:
        raise background_upload.DocumentInputError("聊天室不存在或沒有權限。")
    message, ids, _ = background_upload.current_turn(
        chat.chat,
        metadata.get("user_message_id"),
        request_id,
        require_instruction=False,
    )
    if ids and any(not isinstance(key, str) for key in ids):
        raise background_upload.DocumentInputError("請先上傳圖片檔，再提交公文工作。")
    if ids:
        _, files = await pipe.owned_sources([{"id": key} for key in ids], owner)
        if {f.id for f in files} != set(ids):
            raise background_upload.DocumentInputError(
                "本次附件不存在、非本人所有或格式不支援，未開始處理。"
            )
    functions = background_upload._webui_functions.attribute("Functions")
    function = await functions.get_function_by_id("official_document_processor")
    if not function or not function.is_active:
        raise background_upload.DocumentInputError("公文處理服務尚未啟用。")
    if not ids:
        answer = await pipe.clarifications.complete(
            body={"messages": [{"role": "user", "content": message}]},
            user_id=owner,
            scope=pipe.clarifications.scope(owner, chat_id),
            request=None,
        )
        if answer is None:
            raise background_upload.DocumentInputError(
                "目前沒有可續接的期限選擇，請重新附加公文。"
            )
        return answer
    service = background_upload.configured_service()
    queue = service.queue
    ledger = queue_for(
        pipe.sources.engine.DocumentUploadQueue, queue.store.dsn, queue.store.schema
    )
    # The existing WorkQueue hashes Python's sorted JSON, including its whitespace
    # and floating-point representation. Replays must also recognize pre-migration rows.
    payload = json.dumps(
        {
            "operation": "document",
            "sources": [background_upload.source_identity(f) for f in files],
            "valves": pipe.valves.model_dump(mode="json"),
            "content_hash": background_upload.workflow_revision(function.content),
        },
        ensure_ascii=False,
        sort_keys=True,
    )
    key = await service._io(
        ledger.submit,
        owner,
        chat_id,
        request_id,
        payload,
        queue.max_pending,
        queue.max_per_user,
    )
    return await background_upload.wait_for_result(service, owner, key, emitter)
