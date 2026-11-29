"""Private live-cookie adapter for a generation-fenced EIP credential change."""

from __future__ import annotations
import asyncio
import json
import time

from examples.official_document_workflow.infrastructure.storage.state import Link


def install_login(adapter_type, module):
    async def login(adapter, account, password):
        page = await adapter.request("GET", "/login")
        token = module.csrf_token(page)
        form = module.login_request(account, password)
        try:
            response = await adapter.request(
                "POST", "/rpc2.php", data=form, limit=4 * 1024 * 1024
            )
        finally:
            form.clear()
        ustr, identity, landing = module.landing_request(response, token)
        page = await adapter.request("POST", "/tw/findex.php", data=landing)
        adapter.ustr, adapter.user_id = ustr, identity
        ticket = module.upload_session(page)
        if ticket:
            adapter.upload_token = ticket
        adapter.client.cookies.set("u_str", ustr, domain="eip.jiedar.com.tw", path="/")

    adapter_type.login = login


async def read_step(reader):
    data = await asyncio.wait_for(reader.readline(), 30)
    if not data:
        raise ConnectionError("Binding operation interrupted.")
    value = json.loads(data)
    if not isinstance(value, dict):
        raise ValueError("Invalid binding response.")
    return value


async def update(resources, owner, action, reader, writer, reply, factory):
    if action not in {"login", "restore", "unlink", "pause"}:
        raise ValueError("Invalid binding operation.")
    state = resources.state
    if action == "login":
        await state.sweep()
        try:
            state.allow_login(owner)
        except ValueError:
            return await reply(writer, {"rejected": "rate"})
        pending = getattr(state, "native_binding_pending", None)
        if pending is None:
            pending = state.native_binding_pending = {}
        if (
            owner not in state.links
            and owner not in pending
            and len(set(state.links) | set(pending)) >= 64
        ):
            return await reply(writer, {"rejected": "capacity"})
        pending[owner] = pending.get(owner, 0) + 1
    try:
        async with state.session_lock(owner):
            await reply(writer, {"ready": True})
            if action in {"pause", "unlink"}:
                try:
                    step = await read_step(reader)
                    if step.get("commit") is not True:
                        raise ValueError("Invalid binding acknowledgement.")
                finally:
                    # The database deletion may have committed before its ack.
                    if action == "unlink":
                        await state.unlink(owner)
                return await reply(
                    writer,
                    {
                        "value": {"paused": True}
                        if action == "pause"
                        else {"linked": False}
                    },
                )
            request = await read_step(reader)
            if request.get("abort") is True:
                return
            secret = request.pop("credentials")
            adapter = factory()
            installed = False
            try:
                account = secret["account"]
                try:
                    await adapter.login(account, secret.pop("password"))
                except Exception:
                    return await reply(writer, {"rejected": "login"})
                finally:
                    secret.clear()
                # No cookie or session token crosses this socket. Retain a
                # transient login only after the durable binding decision.
                try:
                    await reply(writer, {"identity": adapter.user_id})
                    step = await read_step(reader)
                except (ConnectionError, TimeoutError, ValueError, OSError):
                    if action == "login":
                        await state.unlink(owner)
                    raise
                if step.get("abort") is True:
                    return
                if step.get("commit") is not True:
                    await state.unlink(owner)
                    raise ValueError("Invalid binding acknowledgement.")
                binding = step["binding"]
                old = state.links.get(owner)
                if (
                    action == "restore"
                    and old
                    and old.binding_generation == binding
                    and old.adapter.user_id == adapter.user_id
                ):
                    async with old.lock:
                        previous = old.adapter
                        old.adapter = adapter
                        old.expires = time.time() + 7200
                        installed = True
                        await previous.close()
                    link = old
                else:
                    await state.unlink(owner)
                    link = state.links[owner] = Link(
                        adapter, account, binding_generation=binding
                    )
                    installed = True
                return await reply(
                    writer, {"value": {"linked": True, "expires": link.expires}}
                )
            finally:
                if not installed:
                    await adapter.close()
    finally:
        if action == "login":
            pending[owner] -= 1
            if pending[owner] == 0:
                del pending[owner]
