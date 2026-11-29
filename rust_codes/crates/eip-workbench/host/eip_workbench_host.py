"""Install the local Unix-socket adapter into the existing WebUI application.

Run the installation's WebUI launcher with this module's create_app factory.
The socket directory must belong to the WebUI account and have mode 0700.
"""

from __future__ import annotations
import asyncio
from contextlib import asynccontextmanager, contextmanager, suppress
import fcntl
import json
import os
from pathlib import Path
import socket
import stat
import tempfile

from examples.identity.adapters.webui import verified_user
from examples.official_document_workflow.infrastructure.eip.netask import Netask
from examples.official_document_workflow.infrastructure.eip.sessions import (
    manual_session,
)
from examples.official_document_workflow.services.output_delivery import (
    output_part,
    output_job,
)
from examples.shared.runtime.io import run_sync


async def store_source(*args, **kwargs):
    from native_document_runtime import store_source as store

    return await store(*args, **kwargs)


async def process_sources(*args, **kwargs):
    from native_document_runtime import process_sources as process

    return await process(*args, **kwargs)


async def reply(writer, data):
    writer.write(
        json.dumps(data, ensure_ascii=False, separators=(",", ":")).encode() + b"\n"
    )
    await writer.drain()


async def dispatch(resources, request, reader, writer):
    owner = request["owner"]
    user = await verified_user(owner)
    if user.get("id") != owner or user.get("role") not in ("user", "admin"):
        raise ValueError("Open WebUI 帳號尚未獲准。")
    op = request["operation"]
    if op == "chat_event":
        from chat_events import publish

        await publish(owner, request)
        return await reply(writer, {"value": True})
    if op in {"session_view", "legacy_job"}:
        state = resources.state
        await state.sweep()
        if op == "legacy_job":
            try:
                job = state.owned(state.jobs, request["id"], owner)
            except ValueError:
                return await reply(writer, {"value": None})
            return await reply(
                writer,
                {
                    "value": {
                        k: v for k, v in job.items() if k not in {"owner", "expires"}
                    }
                },
            )
        link = state.links.get(owner)
        jobs = [
            {"id": key, "status": row["status"], "progress": row.get("progress", "")}
            for key, row in state.jobs.items()
            if row["owner"] == owner
        ]
        return await reply(
            writer,
            {
                "value": {
                    "linked": link is not None,
                    "account": link.account if link else None,
                    "expires": link.expires if link else None,
                    "jobs": jobs,
                }
            },
        )
    if op == "binding":
        from native_binding import update

        return await update(
            resources, owner, request["action"], reader, writer, reply, Netask
        )
    if op in ("health", "runtime_capacity"):
        if user.get("role") != "admin":
            raise ValueError("需要管理員權限。")
        if op == "health":
            from dataclasses import asdict

            value = {
                name: asdict(resources.health[name])
                for name in ("scheduler", "cleanup", "outputs")
            }
        else:
            from examples.shared.runtime import concurrency as limits

            state = resources.state
            value = {
                "documents": {
                    "limit": limits.DOCUMENTS.limit,
                    "active": len(limits.DOCUMENTS.active),
                    "resource_waiting": len(limits.DOCUMENTS.waiting),
                },
                "eip": {
                    "limit": state.processing.limit,
                    "active": len(state.processing.active),
                    "waiting": len(state.processing.waiting),
                    "manual_tasks": sum(not task.done() for task in state.tasks),
                    "automatic_accounts": len(state.automatic_tasks),
                },
                "models": {
                    "limit": limits.MODEL_LIMIT,
                    "active": limits.MODEL_LIMIT - limits.MODELS._value,
                },
                "ocr": {
                    "limit": limits.OCR_LIMIT,
                    "active": limits.OCR_LIMIT - limits.OCR._value,
                },
            }
        return await reply(writer, {"value": value})
    if op == "analyze":

        async def emit(event):
            if event.get("type") == "status":
                await reply(
                    writer,
                    {"progress": event.get("data", {}).get("description", "處理中")},
                )

        # The existing workflow validates current file ownership, source groups,
        # model billing attribution, semantic evidence and all exported artifacts.
        with output_job(owner, request["job"]):
            result = await process_sources(
                owner,
                request["ids"],
                request["instruction"],
                emit,
                groups=request["groups"],
            )
        return await reply(writer, {"value": result})
    state = resources.state
    storage = await run_sync(lambda: resources.store)
    await state.sweep()
    async with manual_session(owner, state, storage, factory=Netask) as current:
        link = current.link
        if op == "session":
            return await reply(
                writer,
                {
                    "value": {
                        "generation": link.generation,
                        "binding": link.binding_generation,
                        "identity": link.adapter.user_id,
                        "expires": link.expires,
                        "legacy_count": len(state.jobs),
                        "busy": any(
                            j.get("owner") == owner
                            and j.get("status") in ("queued", "running")
                            for j in state.jobs.values()
                        ),
                    }
                },
            )
        if link.generation != request.get("generation"):
            raise ValueError("EIP 帳號已變更，工作未執行。")
        if op in {
            "calendar_input",
            "calendar_stage",
            "calendar_check",
            "calendar_commit",
        }:
            from calendar_operations import execute

            return await reply(
                writer, {"value": await execute(resources, current, owner, request)}
            )
        if op == "documents":
            value = await current.read(
                "documents",
                request["folder"],
                request["start"],
                request["end"],
                request["page"],
            )
        elif op == "attachments":
            value = await current.read(
                "attachments", request["document"]["id"], request["document"]["folder"]
            )
        elif op == "legacy_doc":
            value = link.documents[request["handle"]]
        elif op == "legacy":
            value = []
            for handle in request["handles"]:
                value.append(link.attachments[handle])
        elif op == "download":
            item = request["attachment"]
            rows = await current.read(
                "attachments", item["document"]["id"], item["document"]["folder"]
            )
            if {"name": item["name"], "url": item["url"]} not in rows:
                raise ValueError("附件已變更或不再可存取。")
            spool = await current.read("download", item["url"], item["name"])
            try:
                size = await run_sync(spool.seek, 0, 2)
                await run_sync(spool.seek, 0)
                await reply(writer, {"length": size})
                while block := await run_sync(spool.read, 1024 * 1024):
                    writer.write(block)
                    await writer.drain()
            finally:
                await run_sync(spool.close)
            return
        elif op == "source":
            # Native conversion happens before this WebUI storage ABI call. No
            # path from the Rust process is interpreted as a server filesystem path.
            remaining = request["length"]
            if type(remaining) is not int or remaining <= 0:
                raise ValueError("附件內容無效。")
            with tempfile.SpooledTemporaryFile(max_size=8 * 1024 * 1024) as spool:
                while remaining:
                    block = await reader.readexactly(min(remaining, 1024 * 1024))
                    await run_sync(spool.write, block)
                    remaining -= len(block)
                await run_sync(spool.seek, 0)
                with output_job(owner, request["job"]), output_part(request["part"]):
                    saved = await store_source(owner, spool, Path(request["name"]).name)
            value = {"id": saved.id}
        else:
            raise ValueError("Invalid private operation.")
    await reply(writer, {"value": value})


async def connection(resources, reader, writer):
    try:
        with resources.bind():
            request = json.loads(await reader.readline())
            await dispatch(resources, request, reader, writer)
    except Exception:
        # Input, model output, cookies and connection details must stay private.
        with suppress(ConnectionError, OSError):
            await reply(writer, {"error": "EIP 公文處理失敗，請檢查服務狀態。"})
    finally:
        writer.close()
        with suppress(ConnectionError, OSError):
            await writer.wait_closed()


@contextmanager
def private_socket():
    path = Path(os.environ["RUST_EIP_HOST_SOCKET"])
    parent = path.parent.lstat()
    if (
        not path.is_absolute()
        or not stat.S_ISDIR(parent.st_mode)
        or parent.st_uid != os.geteuid()
        or stat.S_IMODE(parent.st_mode) != 0o700
    ):
        raise ValueError(
            "EIP socket requires a private directory owned by the WebUI account."
        )
    flags = os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK
    with os.fdopen(os.open(str(path) + ".lock", flags, 0o600), "rb") as lease:
        metadata = os.fstat(lease.fileno())
        if (
            not stat.S_ISREG(metadata.st_mode)
            or metadata.st_uid != os.geteuid()
            or metadata.st_mode & 0o077
            or metadata.st_nlink != 1
        ):
            raise ValueError("Invalid EIP socket lock.")
        try:
            fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as exc:
            raise RuntimeError("EIP socket is already in use.") from exc
        try:
            stale = path.lstat()
        except FileNotFoundError:
            pass
        else:
            if not stat.S_ISSOCK(stale.st_mode) or stale.st_uid != os.geteuid():
                raise ValueError("Invalid EIP socket path.")
            with socket.socket(socket.AF_UNIX) as probe:
                try:
                    probe.connect(str(path))
                except ConnectionRefusedError:
                    path.unlink()
                else:
                    raise RuntimeError("EIP socket is already in use.")
        yield path


def create_app():
    from examples.openwebui.app import create_app as existing_app

    return _install(existing_app)


def create_dev_app():
    from examples.deployment.dev.app import create_app as dev_app

    from native_dev_identity import install

    app = _install(dev_app)
    install(app)
    return app


def _install(existing_app):
    from examples.openwebui.app import webui_app

    if os.getenv("RUST_AGENT_EXTERNAL_WORKER") == "1" and not getattr(
        webui_app.state, "native_eip_adapter_installed", False
    ):
        if getattr(webui_app.state, "webui_integrations_installed", False):
            raise RuntimeError(
                "Select the external Agent worker before starting WebUI."
            )
        from external_agent_worker import install as external_worker

        external_worker()
    if os.getenv("RUST_WEBUI_USAGE_FUNCTIONS") == "1":
        from native_usage_functions import install as install_usage_functions

        install_usage_functions()
    if os.getenv("RUST_AGENT_PIPE_SOCKET"):
        from native_agent_pipe import install as install_agent_pipe

        install_agent_pipe()
    if not getattr(webui_app.state, "native_eip_adapter_installed", False):
        from native_calendar import install
        from native_binding import install_login

        from native_document_pipe import install as install_document_pipe

        install_login(Netask, install())
        install_document_pipe()
    if os.getenv("RUST_EIP_SCHEDULER") == "1" and not getattr(
        webui_app.state, "native_eip_adapter_installed", False
    ):
        from native_scheduler import NativeScheduler

        if getattr(webui_app.state, "webui_integrations_installed", False):
            raise RuntimeError(
                "EIP scheduler must be selected before WebUI integration startup."
            )
        host_lifespan = webui_app.router.lifespan_context

        @asynccontextmanager
        async def install_scheduler(app):
            # WorkflowLifespan binds resources before entering the raw host;
            # its supervision starts only after this context yields.
            async with host_lifespan(app):
                resources = app.state.workflow
                resources._scheduler = NativeScheduler(resources)
                yield

        webui_app.router.lifespan_context = install_scheduler
    app = existing_app()
    if getattr(app.state, "native_eip_adapter_installed", False):
        return app
    original = app.router.lifespan_context

    @asynccontextmanager
    async def lifespan(app):
        with private_socket() as path:
            async with original(app):
                server = await asyncio.start_unix_server(
                    lambda r, w: connection(app.state.workflow, r, w),
                    str(path),
                    limit=16 * 1024 * 1024,
                )
                bound = path.lstat()
                try:
                    path.chmod(0o600)
                    async with server:
                        yield
                finally:
                    with suppress(FileNotFoundError):
                        if os.path.samestat(bound, path.lstat()):
                            path.unlink()

    app.router.lifespan_context = lifespan
    app.state.native_eip_adapter_installed = True
    return app
