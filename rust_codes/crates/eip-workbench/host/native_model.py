"""Keep WebUI admission and content-cache keys around native one-shot Responses calls."""

import json
from functools import wraps

from examples.identity.adapters import webui
from examples.official_document_workflow.application.prompts import (
    INSTRUCTION_PLANNER_PROMPT,
    PENDING_REMINDER_RESOLUTION_PROMPT,
)
from examples.official_document_workflow.domain.calendar.contracts import (
    model_request_schema,
)
from examples.official_document_workflow.domain.documents import (
    CloudRateLimited,
    CloudTemporaryFailure,
    ProcessingError,
)
from examples.official_document_workflow.infrastructure.storage.processing_cache import (
    active_requests,
)
from examples.official_document_workflow.services.transport import ModelTransport
from examples.shared.runtime import concurrency
from examples.shared.runtime.usage import document_subject


def admitted(function):
    @wraps(function)
    async def invoke(transport, *args, **kwargs):
        token = None
        owner = transport._usage_owner
        if owner:
            try:
                profile = await webui.verified_user(owner)
                subject = transport.factory.verified_subject(owner, profile)
            except Exception as exc:
                raise concurrency.ModelNotStarted(str(exc)) from exc
            token = document_subject.set(subject)
        try:
            async with concurrency.MODELS:
                return await function(transport, *args, **kwargs)
        finally:
            if token is not None:
                document_subject.reset(token)

    return invoke


class NativeModelTransport(ModelTransport):
    def __init__(self, request, parser, emit_status, factory):
        super().__init__(request, parser, emit_status)
        self.factory = factory

    def prepare(self, *, purpose, developer, message, **fields):
        return self.factory(
            json.dumps(
                {
                    "purpose": purpose,
                    "developer": developer,
                    "message": message,
                    **fields,
                },
                ensure_ascii=False,
            ),
            document_subject.get(),
        )

    async def planner(self, purpose, prompt, message, choices=()):
        try:
            prepared = self.prepare(
                purpose=purpose,
                developer=prompt,
                message=message,
                options=choices,
                model=self.valves.instruction_plan_model,
                tokens=self.valves.instruction_plan_max_output_tokens,
                timeout=self.valves.instruction_plan_timeout_seconds,
            )
        except ValueError as exc:
            raise ValueError(
                (
                    "instruction planner"
                    if purpose == "plan"
                    else "pending reminder resolver"
                )
                + " unavailable"
            ) from exc
        reply = json.loads(await prepared.send())
        if "value" in reply:
            return reply["value"]
        action = (
            "instruction planner" if purpose == "plan" else "pending reminder resolver"
        )
        if reply["error"] == "http":
            raise ValueError(f"{action} returned HTTP {reply['status']}")
        raise ValueError(f"{action} unavailable")

    @admitted
    async def _cloud_instruction_plan_payload(self, current_message):
        return await self.planner("plan", INSTRUCTION_PLANNER_PROMPT, current_message)

    @admitted
    async def _cloud_pending_reminder_choice_payload(
        self, current_message, deadline_options
    ):
        return await self.planner(
            "choice",
            PENDING_REMINDER_RESOLUTION_PROMPT,
            current_message,
            deadline_options,
        )

    @admitted
    async def analyze_text(
        self, source, *, prompt=None, schema=None, max_output_tokens=None
    ):
        if schema is not None:
            schema = model_request_schema(schema)
        try:
            prepared = self.prepare(
                purpose="analysis",
                developer=prompt
                if prompt is not None
                else self.parser.values._cloud_ocr_text_prompt(source.kind),
                message=source.text,
                source=source.kind,
                model=self.valves.cloud_ocr_text_model,
                effort=self.valves.cloud_ocr_text_reasoning_effort,
                schema=schema,
                tokens=max_output_tokens
                or self.valves.cloud_ocr_text_max_output_tokens,
                explicit_tokens=max_output_tokens is not None,
                timeout=self.valves.cloud_ocr_text_timeout_seconds,
            )
        except ValueError as exc:
            raise ProcessingError("雲端公文欄位判讀未完成") from exc
        cache = active_requests.get()
        if cache is not None:
            key = cache.key("model", prepared.base, schema, json.loads(prepared.body))
            cached = await cache.get(key)
            if cached is not None:
                await self.emit_status(
                    cache.emitter, "沿用相同文件與設定的判讀結果，正在核對原文證據。"
                )
                return cached
        reply = json.loads(await prepared.send())
        if "value" in reply:
            if cache is not None:
                cache.put(key, reply["value"])
            return reply["value"]
        if reply["error"] == "transport":
            raise CloudTemporaryFailure(
                "雲端模型連線中斷或逾時；來源保留，未據此產生行程。"
            )
        if reply["error"] == "http" and reply["status"] == 429:
            raise CloudRateLimited(
                "雲端模型達到速率或額度限制（HTTP 429）；本次判讀未完成，未反覆重送或據此匯入行事曆。"
            )
        if reply["error"] == "http" and reply["status"] in (408, 500, 502, 503, 504):
            raise CloudTemporaryFailure(
                "雲端模型服務暫時無法完成請求；來源保留，未據此產生行程。"
            )
        if reply["error"] == "incomplete":
            raise ProcessingError(
                "雲端回應未完整產生；已保留來源，未以截斷內容產生或匯入行程。"
            )
        raise ProcessingError("雲端公文欄位判讀未完成")
