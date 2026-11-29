"""Run the existing consented account operation under the Rust dispatcher."""

from __future__ import annotations

import asyncio
import json
import os
from pathlib import Path
import shutil

from native_automatic import NativeAutomaticAccount
from examples.shared.runtime.workers import LeaseBusy


class NativeScheduler:
    def __init__(self, resources, account=None):
        self.resources = resources
        self.account = account

    async def run(self):
        resources = self.resources
        running = resources.state.automatic_tasks
        if running:
            raise ValueError("自動排程器已啟動。")
        account = self.account or NativeAutomaticAccount(
            resources.store, resources.journal, resources.state.processing
        )
        if self.account is None:
            account.key_file = resources.settings.key
        directory = os.environ.get("RUST_EIP_BIN_DIR")
        executable = (
            Path(directory, "eip-scheduler")
            if directory
            else shutil.which("eip-scheduler")
        )
        if not executable:
            raise RuntimeError("找不到 EIP 排程程式。")
        worker = await asyncio.create_subprocess_exec(
            executable,
            "--slots",
            str(resources.state.processing.limit),
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            env={
                **os.environ,
                "EIP_DATABASE_URL": resources.settings.dsn,
                "EIP_DB_SCHEMA": resources.settings.schema,
                "EIP_AUTOMATION_KEY_FILE": str(resources.settings.key),
            },
        )

        async def process(owner, generation):
            kind = None
            try:
                await account.run(owner, generation)
            except Exception as exc:
                kind = type(exc).__name__
                if not kind.isascii() or not kind.isidentifier() or len(kind) > 128:
                    kind = "RuntimeError"
            worker.stdin.write(
                json.dumps(
                    {"owner": owner, "generation": generation, "error_type": kind}
                ).encode()
                + b"\n"
            )
            await worker.stdin.drain()

        try:
            while response := await worker.stdout.readline():
                snapshot = json.loads(response)
                if snapshot.get("standby"):
                    raise LeaseBusy("此資料庫的 EIP 排程器已由其他程序執行。")
                for owner, task in list(running.items()):
                    if task.done():
                        del running[owner]
                        task.result()
                for claim in snapshot["claims"]:
                    owner = claim["owner"]
                    if owner in running:
                        raise RuntimeError("重複的自動排程帳號。")
                    running[owner] = asyncio.create_task(
                        process(owner, claim["generation"])
                    )
                resources.health["scheduler"].beat()
            raise RuntimeError("EIP 排程程式已停止。")
        finally:
            # Keep the child's database lease until outstanding account workers
            # have observed cancellation; these can own an external write or receipt.
            for task in running.values():
                if not task.done():
                    task.cancel()
            await asyncio.gather(*running.values(), return_exceptions=True)
            running.clear()
            worker.stdin.close()
            try:
                await asyncio.wait_for(worker.wait(), 10)
            except TimeoutError:
                worker.kill()
                await worker.wait()
