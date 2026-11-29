"""title: 公文 PDF／Word／ODT／圖片批次
author: Visionnaire
version: 3.16.0-rust.1
required_open_webui_version: 0.11.1
description: 依已驗證的附件與當次指令，產生改名 PDF、可編輯版面 Word 及行事曆 CSV。
"""

from __future__ import annotations

from typing import Any

from examples.shared.runtime.concurrency import document_request
from examples.shared.runtime.io import run_sync
from native_document_runtime import NativeProcessor


class Pipe(NativeProcessor):
    @document_request
    async def pipe(
        self,
        body: dict[str, Any],
        __user__: dict[str, Any] | None = None,
        __files__: list[dict[str, Any]] | None = None,
        __request__: Any = None,
        __event_emitter__: Any = None,
        __chat_id__: str | None = None,
        __task__: str | None = None,
        __metadata__: dict[str, Any] | None = None,
    ) -> str:
        if __request__ is not None and not __task__:
            await run_sync(
                __request__.app.state.workflow.configure_document_cache, self
            )
        return await self.process(
            body,
            __user__,
            __files__,
            __request__,
            __event_emitter__,
            __chat_id__,
            __task__,
            __metadata__,
        )
