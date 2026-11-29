"""Bind signed-in EIP and WebUI file operations to the native automatic task."""

from __future__ import annotations

import asyncio
from contextlib import AsyncExitStack, closing
from functools import partial
import json
import os
from pathlib import Path
import shutil

from examples.official_document_workflow.application import integration
from examples.official_document_workflow.application.automatic_task import AutomaticTask
from examples.official_document_workflow.application.automation import AutomaticAccount
from examples.official_document_workflow.domain.calendar.relative_dates import (
    ReceiptContext,
)
from examples.official_document_workflow.infrastructure.eip.automatic_session import (
    AutomaticSession,
)
from examples.official_document_workflow.services.output_delivery import output_part
from examples.shared.runtime.io import run_sync


class NativeAutomaticTask(AutomaticTask):
    def finished(self, task):
        if task.cancelled() or task.exception() is None:
            return
        # A native checkpoint may have committed before the host received its
        # acknowledgment. Reload the same generation before recording the failure.
        with self.db.db() as connection:
            latest = connection.execute(
                "SELECT t.phase,t.payload FROM tasks t JOIN accounts a ON a.owner=t.owner AND a.identity=t.identity "
                "WHERE t.id=%s AND t.owner=%s AND a.generation=%s AND a.enabled",
                (self.task["id"], self.owner, self.adapter.generation),
            ).fetchone()
        if latest is None:
            return
        self.task.update(
            phase=latest["phase"], payload=self.db.decode(self.owner, latest["payload"])
        )
        super().finished(task)

    async def download(self):
        return await self.phase("discovered")

    async def analyze(self):
        if not await run_sync(self.allowed):
            self.stopped = True
            return False
        return await self.phase("downloaded")

    async def phase(self, phase):
        from native_document_runtime import binary

        worker = await asyncio.create_subprocess_exec(
            binary("eip-automatic-task"),
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            limit=64 * 1024 * 1024,
            env={
                **os.environ,
                "EIP_DATABASE_URL": self.db.dsn,
                "EIP_DB_SCHEMA": self.db.schema,
                "EIP_AUTOMATION_KEY_FILE": str(self.key_file),
            },
        )
        try:

            async def send(value):
                worker.stdin.write(
                    json.dumps(value, ensure_ascii=False).encode() + b"\n"
                )
                await worker.stdin.drain()

            await send(
                {
                    "phase": phase,
                    "task_id": self.task["id"],
                    "owner": self.owner,
                    "generation": self.adapter.generation,
                    "tracking": bool(self.config.get("tracking_reminders_enabled")),
                }
            )
            while line := await worker.stdout.readline():
                command = json.loads(line)
                if "finished" in command:
                    if (
                        type(command["finished"]) is not bool
                        or await worker.wait() != 0
                    ):
                        raise ValueError("公文處理程式未完成。")
                    return command["finished"]
                value = await self.operate(command["op"], command["request"])
                await send({"value": value})
            raise ValueError("公文處理程式未完成。")
        finally:
            worker.stdin.close()
            if worker.returncode is None:
                await worker.wait()

    async def operate(self, op, data):
        from native_document_runtime import store_source, process_sources

        if op == "checkpoint":
            self.task.update(phase=data["phase"], payload=data["payload"], retry_at=0)
            return None
        if not await run_sync(self.allowed) or not await self.verify(self.owner):
            self.stopped = True
            raise ValueError("自動處理已暫停或帳號權限已變更。")
        if op == "active":
            return None
        if op == "detail":
            self.stage = "attachments"
            detail = await self.adapter.read(
                "document_detail", data["id"], data["folder"]
            )
            return {
                "context": ReceiptContext.from_detail(data["id"], detail).record(),
                "attachments": detail["attachments"],
            }
        if op == "download":
            self.stage = "download"
            attachment = data["attachment"]
            with closing(
                await self.adapter.read(
                    "download", attachment["url"], attachment["name"]
                )
            ) as source:

                def transfer():
                    with Path(data["path"]).open("xb") as out:
                        shutil.copyfileobj(source, out)

                await run_sync(transfer)
            return None
        if op == "source":
            self.stage = "source_file"
            with Path(data["path"]).open("rb") as pdf, output_part(data["part"]):
                result = await store_source(self.owner, pdf, data["name"])
            return result.id
        self.stage = "processing"
        if op == "retained":
            return await integration.retained_document_exports(
                self.owner, data["exports"], data["ids"], data["hashes"]
            )
        if op == "analyze":
            context = data["context"]
            date_context = ReceiptContext(
                context["flow_id"],
                context["reference_number"],
                context["received_date"],
            )
            try:
                result = await process_sources(
                    self.owner,
                    data["ids"],
                    "",
                    None,
                    groups=[data["ids"]],
                    date_context=date_context,
                    calendar_only=data["calendar_only"],
                    tracking_reminders=data["tracking"],
                )
            except integration.DocumentValidationError as error:
                return {"validation_issue": error.issue}
            return {"output": result}
        raise ValueError("Invalid automatic account operation.")


class NativeAutomaticAccount(AutomaticAccount):
    async def pending_batch(self, owner, identity, generation, documents):
        from native_document_runtime import binary

        process = await asyncio.create_subprocess_exec(
            binary("eip-automatic-batch"),
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            env={
                **os.environ,
                "EIP_DATABASE_URL": self.db.dsn,
                "EIP_DB_SCHEMA": self.db.schema,
                "EIP_AUTOMATION_KEY_FILE": str(self.key_file),
            },
        )
        data = {
            "owner": owner,
            "identity": identity,
            "generation": generation,
            "documents": documents,
        }
        try:
            output, _ = await process.communicate(
                json.dumps(data, ensure_ascii=False).encode()
            )
        finally:
            if process.returncode is None:
                process.kill()
                await process.wait()
        if process.returncode:
            raise ValueError("無法取得 EIP 自動處理佇列。")
        return json.loads(output)

    async def run(self, owner, generation):
        db, journal = self.db, self.journal
        allowed = partial(db.active, owner, generation)
        if not await run_sync(allowed):
            return
        if not await self.verify(owner):
            await run_sync(db.pause, owner)
            return
        config = await run_sync(db.account, owner)
        async with AsyncExitStack() as stack:
            adapter = AutomaticSession(db, owner, generation, self.factory, self.verify)
            stack.push_async_callback(adapter.close)
            await adapter.login()
            if not await run_sync(allowed):
                return
            supersession = await adapter.reconcile_calendar(journal, allowed=allowed)
            docs = await adapter.read("automatic_documents", config["scan_start"])
            pending = await self.pending_batch(owner, adapter.user_id, generation, docs)
            completed = 0
            for entry in pending:
                item = entry["task"]
                if not await run_sync(allowed):
                    break
                if entry["eligible"] is None:
                    raise ValueError("缺少文件匣紀錄時間。")
                if not entry["eligible"]:
                    item["payload"]["notice"] = (
                        "文件匣紀錄時間早於固定抓取起點，未自動處理；需要時請手動選取。"
                    )
                    await run_sync(db.save_task, item, "outside_scope", item["payload"])
                    continue
                worker = NativeAutomaticTask(
                    db,
                    journal,
                    owner,
                    item,
                    adapter,
                    config,
                    allowed,
                    self.verify,
                    self.slots,
                )
                worker.key_file = self.key_file
                task = asyncio.create_task(worker.run())
                try:
                    if await task:
                        completed += 1
                except BaseException:
                    await run_sync(worker.finished, task)
                    raise
                if worker.stopped:
                    break
            message = f"本輪完成 {completed} 份。下次每小時檢查其他尚未失敗的文件。"
            if supersession["removed"]:
                message += (
                    f"已保留人工行程並清理 {supersession['removed']} 筆 AI 複本。"
                )
            if supersession["needs_review"]:
                message += f"另有 {supersession['needs_review']} 筆行程清理待核對。"
            await run_sync(
                db.finish, owner, generation, message, failed=not adapter.usable
            )
