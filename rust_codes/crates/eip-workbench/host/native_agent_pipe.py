"""WebUI function ABI for the Rust-owned durable Company Agent queue."""

import asyncio
import os
import stat
from contextlib import suppress
from pathlib import Path

import aiohttp

from examples.identity.adapters.webui import verified_user


def pipe_socket():
    path = Path(os.environ["RUST_AGENT_PIPE_SOCKET"])
    parent, endpoint = path.parent.lstat(), path.lstat()
    if (
        not path.is_absolute()
        or not stat.S_ISDIR(parent.st_mode)
        or parent.st_uid != os.geteuid()
        or parent.st_mode & 0o077
        or not stat.S_ISSOCK(endpoint.st_mode)
        or endpoint.st_uid != os.geteuid()
        or endpoint.st_mode & 0o077
    ):
        raise ValueError("工作服務連線無效。")
    return path


async def run_pipe(body, user, metadata, emitter=None, task=None):
    if task:
        return "公司工作助理"
    owner = (await verified_user((user or {}).get("id")))["id"]
    meta = metadata or {}
    chat, message = meta.get("chat_id"), meta.get("message_id")
    if not chat or not message:
        raise ValueError("請在已儲存的聊天室使用公司工作助理。")
    path = pipe_socket()
    async with aiohttp.ClientSession(
        connector=aiohttp.UnixConnector(path=str(path)),
        timeout=aiohttp.ClientTimeout(total=120),
    ) as client:

        async def call(method, payload):
            async with client.post(
                "http://localhost/" + method, json=payload
            ) as response:
                value = await response.json()
                if response.status != 200:
                    raise ValueError(value.get("detail") or "工作服務暫時無法使用。")
                return value

        job = (
            await call(
                "submit",
                {
                    "owner": owner,
                    "chat": chat,
                    "message": message,
                    "user_message": meta.get("user_message_id"),
                },
            )
        )["job"]
        previous = None

        async def progress(description, done):
            nonlocal previous
            status = (description, done)
            if emitter and status != previous:
                with suppress(Exception):
                    await emitter(
                        {
                            "type": "status",
                            "data": {"description": description, "done": done},
                        }
                    )
            previous = status

        await progress("已接收，正在處理；進度與結果會顯示在此聊天。", False)
        while True:
            result = await call("observe", {"owner": owner, "chat": chat, "job": job})
            await progress(result["description"], result["done"])
            if result["done"]:
                return result["content"]
            await asyncio.sleep(1)


def install():
    # WebUI resolves the installed Pipe via this Python ABI.
    from company_agent.api import pipe

    pipe.run_pipe = run_pipe
