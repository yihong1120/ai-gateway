"""Translate the SDK's final HTTPX request to the private Rust worker socket."""

import asyncio
import contextvars
import json
import os
import struct

import httpx

model_job = contextvars.ContextVar("company_agent_model_job")
META = 64 * 1024
BODY = 64 * 1024 * 1024


async def read_frame(reader, limit):
    size = struct.unpack("!I", await reader.readexactly(4))[0]
    if size > limit:
        raise ValueError("oversized transport response")
    return await reader.readexactly(size)


async def exchange(path, meta, body=None):
    raw = json.dumps(meta, ensure_ascii=False, separators=(",", ":")).encode()
    if len(raw) > META or (body is not None and len(body) > BODY):
        raise ValueError("oversized model transport frame")
    reader, writer = await asyncio.open_unix_connection(path)
    try:
        writer.write(struct.pack("!I", len(raw)))
        writer.write(raw)
        if body is not None:
            writer.write(struct.pack("!I", len(body)))
            writer.write(body)
        await writer.drain()
        return json.loads(await read_frame(reader, META)), await read_frame(
            reader, BODY
        )
    finally:
        writer.close()
        await writer.wait_closed()


def install_transport(path, token):
    from company_agent.api import service

    original = service.gateway_for_verified_user
    configured = set()
    init_lock = asyncio.Lock()

    class NativeTransport(httpx.AsyncBaseTransport):
        def __init__(self, base, key):
            self.base, self.key = base, key

        async def handle_async_request(self, request):
            owner, subject, job = model_job.get()
            try:
                async with init_lock:
                    if (self.base, self.key) not in configured:
                        confirmation, _ = await exchange(
                            path,
                            {
                                "op": "configure",
                                "token": token,
                                "base": self.base,
                                "key": self.key,
                            },
                        )
                        if confirmation.get("configured") is not True:
                            raise httpx.ConnectError(
                                "worker model configuration rejected", request=request
                            )
                        configured.add((self.base, self.key))
                if request.method != "POST":
                    raise httpx.UnsupportedProtocol(
                        "unexpected model request", request=request
                    )
                limits = request.extensions.get("timeout", {})
                meta, body = await exchange(
                    path,
                    {
                        "op": "request",
                        "token": token,
                        "owner": owner,
                        "subject": subject,
                        "job": job,
                        "url": str(request.url),
                        "headers": list(request.headers.multi_items()),
                        "read_ms": round(1000 * limits.get("read", 60)),
                        "connect_ms": round(1000 * limits.get("connect", 60)),
                    },
                    await request.aread(),
                )
            except (OSError, asyncio.IncompleteReadError, ValueError) as exc:
                raise httpx.ReadError(
                    "worker model transport interrupted", request=request
                ) from exc
            error = meta.get("error")
            if error:
                category = {
                    "timeout": httpx.ReadTimeout,
                    "connect": httpx.ConnectError,
                    "read": httpx.ReadError,
                }.get(error, httpx.RequestError)
                raise category("worker model transport " + error, request=request)
            return httpx.Response(
                meta["status"],
                headers=meta["headers"],
                stream=httpx.ByteStream(body),
                request=request,
            )

    def bind(user, base_url, api_key, model, transport=None):
        if (
            transport is None
            and model_job.get(None) is not None
            and os.environ.get("DATABASE_URL", "").startswith(
                ("postgresql://", "postgres://")
            )
        ):
            transport = NativeTransport(base_url, api_key)
        return original(user, base_url, api_key, model, transport=transport)

    service.gateway_for_verified_user = bind
