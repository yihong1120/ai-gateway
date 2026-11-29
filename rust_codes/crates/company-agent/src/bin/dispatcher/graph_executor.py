"""Private v31 compatibility child. PostgreSQL owns the payload, billing identity and results."""

import asyncio
import base64
import hashlib
import json
import os
import subprocess
import sys
import tempfile
from contextlib import AsyncExitStack

# The dedicated protocol pipe never carries prompt/model or exception bodies.
protocol = sys.stdout
sys.stdout = sys.stderr


def event(kind, **fields):
    protocol.write(json.dumps({"event": kind, **fields}, separators=(",", ":")) + "\n")
    protocol.flush()


def mcp_policy():
    from company_mcp.config import Configuration

    if os.getenv("COMPANY_MCP_ENABLED", "").lower() not in {"true", "1"}:
        return None

    def members(key):
        return tuple(
            item.strip() for item in os.environ[key].split(",") if item.strip()
        )

    issuer = os.environ["COMPANY_MCP_ISSUER"].rstrip("/")
    if (
        os.environ["OPENID_PROVIDER_URL"].split("/.well-known/", 1)[0].rstrip("/")
        != issuer
    ):
        raise ValueError("WebUI and MCP issuer must match")
    return Configuration(
        origin=os.environ["COMPANY_MCP_ORIGIN"],
        issuer=issuer,
        clients=members("COMPANY_MCP_CLIENTS"),
        cidrs=members("COMPANY_MCP_ALLOWED_CIDRS"),
        eip_transport_acknowledged=os.getenv(
            "COMPANY_MCP_EIP_TRANSPORT_ACKNOWLEDGED", ""
        ).lower()
        in {"true", "1"},
    )


async def serve(current, document_limit, reader, model_job, config):
    tasks = {}
    completions = asyncio.Queue()

    async def execute(owner, key):
        row = await current._io(current.queue.get, owner, key)
        if row["status"] != "running":
            raise RuntimeError("lost outstanding queue claim")
        context = model_job.set(
            (owner, row["subject"], key)
            if row["kind"] in {"company", "mcp_analysis"}
            else None
        )
        try:
            await current._run_claimed(row)
        finally:
            model_job.reset(context)

    def completed(task, key):
        completions.put_nowait((key, task))

    sources = current.queue.snapshots
    native_sweep = json.loads(
        os.environ.pop("COMPANY_AGENT_NATIVE_SWEEP_SCOPE", "null")
    ) == [sources.namespace, str(sources.root.resolve())]
    maintenance = (
        [] if native_sweep else [asyncio.create_task(current.maintain_sources())]
    )
    if current.chat_publisher is not None:
        maintenance.append(asyncio.create_task(current.publish_loop()))
    from company_mcp.tools import contract_digest

    projection = (
        [1, config.resource, config.issuer, list(config.clients), contract_digest()]
        if config
        else None
    )
    digest = (
        hashlib.sha256(
            json.dumps(projection, ensure_ascii=False, separators=(",", ":")).encode()
        ).hexdigest()
        if projection
        else None
    )
    event(
        "ready",
        company=current.max_concurrent,
        document=document_limit,
        mcp_contract=digest,
        native_sweep=native_sweep,
    )
    line = asyncio.create_task(reader.readline())
    finished = asyncio.create_task(completions.get())
    try:
        while True:
            done, _ = await asyncio.wait(
                [line, finished, *maintenance], return_when=asyncio.FIRST_COMPLETED
            )
            if any(task in done for task in maintenance):
                raise RuntimeError("resource maintenance stopped")
            if finished in done:
                key, task = finished.result()
                del tasks[key]
                if task.cancelled():
                    await current._io(
                        current.queue.update,
                        key,
                        status="cancelled",
                        progress="已取消",
                    )
                else:
                    task.result()
                event("done", id=key)
                finished = asyncio.create_task(completions.get())
            if line in done:
                data = line.result()
                if not data:
                    break
                cmd = json.loads(data)
                if cmd["op"] == "stop":
                    break
                if cmd["op"] == "metrics":
                    from examples.shared.runtime import concurrency as limits

                    event(
                        "metrics",
                        slots={
                            "models": {
                                "limit": limits.MODEL_LIMIT,
                                "active": limits.MODEL_LIMIT - limits.MODELS._value,
                            },
                            "documents": {
                                "limit": limits.DOCUMENTS.limit,
                                "active": len(limits.DOCUMENTS.active),
                                "waiting": len(limits.DOCUMENTS.waiting),
                            },
                            "ocr": {
                                "limit": limits.OCR_LIMIT,
                                "active": limits.OCR_LIMIT - limits.OCR._value,
                            },
                        },
                    )
                    line = asyncio.create_task(reader.readline())
                    continue
                key = cmd["id"]
                if cmd["op"] == "start" and key not in tasks:
                    task = asyncio.create_task(execute(cmd["owner"], key))
                    tasks[key] = task
                    task.add_done_callback(lambda t, k=key: completed(t, k))
                elif cmd["op"] == "cancel" and key in tasks:
                    if not tasks[key].done() and not tasks[key].cancelling():
                        tasks[key].cancel()
                elif cmd["op"] != "cancel":
                    raise RuntimeError("unexpected control message")
                line = asyncio.create_task(reader.readline())
    finally:
        current.stopping = True
        for task in [line, finished, *tasks.values(), *maintenance]:
            if not task.done() and not task.cancelling():
                task.cancel()
        await asyncio.gather(
            line, finished, *tasks.values(), *maintenance, return_exceptions=True
        )


def bind_rendering(binary):
    # Only this isolated compatibility interpreter binds the renderer. The original role guards,
    # source reads, output hashes, artifact ownership, review and publication approvals remain authoritative.
    from company_agent.services.files import operations

    original = operations.worker

    def render(operation, **args):
        if operation not in ("word", "spreadsheet") and not (
            operation == "extract"
            and args.get("suffix") in (".txt", ".md", ".csv", ".docx", ".pptx")
        ):
            return original(operation, **args)
        if isinstance(args.get("data"), bytes):
            args["data"] = base64.b64encode(args["data"]).decode("ascii")
        response = subprocess.run(
            [
                "prlimit",
                "--cpu=15",
                "--as=1500000000",
                "--fsize=0",
                "--",
                binary,
                "--office-stdio",
            ],
            input=json.dumps(
                {"operation": operation, "args": args}, ensure_ascii=False
            ).encode(),
            capture_output=True,
            check=True,
            timeout=25,
            cwd="/",
            env={"PATH": os.defpath, "LANG": "C.UTF-8", "TOKIO_WORKER_THREADS": "1"},
        )
        if len(response.stdout) > 30_000_000:
            raise ValueError("文件解析回應超過資源上限。")
        output = json.loads(response.stdout)
        return (
            base64.b64decode(output["binary"], validate=True)
            if "binary" in output
            else output["blocks"]
        )

    operations.worker = render


async def main():
    from importlib.util import module_from_spec, spec_from_file_location
    from pathlib import Path

    if not os.environ.get("WEBUI_SECRET_KEY"):
        import secrets

        settings = os.environ.get("COMPANY_AGENT_CONFIG")
        external_tools = (
            json.loads(Path(settings).read_text()).get("mcp_servers")
            if settings
            else None
        )
        encrypted_valves = (
            os.environ.get("ENABLE_VALVE_ENCRYPTION", "").lower() == "true"
        )
        if external_tools or encrypted_valves:
            # Read the same existing key as serve_host when the embedded WebUI must decrypt stored data.
            os.environ["WEBUI_SECRET_KEY"] = (
                Path.cwd() / ".webui_secret_key"
            ).read_text()
        else:
            # WebUI requires a key even for ORM imports. This executor owns no HTTP login or session.
            os.environ["WEBUI_SECRET_KEY"] = secrets.token_urlsafe(48)
    from company_agent.api.service import create_service
    from company_agent.services.external_tools.connection import (
        external_tools_connection,
    )
    from company_mcp.adapters import analysis
    from examples.official_document_workflow.application.output_catalog import (
        OutputCatalog,
    )
    from examples.official_document_workflow.runtime import (
        WorkflowResources,
        WorkflowSettings,
    )
    from examples.shared.runtime.concurrency import DOCUMENTS
    from examples.shared.runtime.database import application_database_pools
    from examples.shared.runtime.jobs import application_jobs

    source = Path(os.environ["COMPANY_AGENT_MODEL_SOCKET"]).with_name(
        "model_transport.py"
    )
    spec = spec_from_file_location("company_agent_worker_model_transport", source)
    transport = module_from_spec(spec)
    spec.loader.exec_module(transport)
    transport.install_transport(
        os.environ.pop("COMPANY_AGENT_MODEL_SOCKET"),
        os.environ.pop("COMPANY_AGENT_MODEL_SOCKET_TOKEN"),
    )
    bind_rendering(os.environ["COMPANY_AGENT_RENDERER"])
    reader = asyncio.StreamReader(limit=8192)
    pipe, _ = await asyncio.get_running_loop().connect_read_pipe(
        lambda: asyncio.StreamReaderProtocol(reader), sys.stdin
    )
    async with AsyncExitStack() as scope:
        scope.callback(pipe.close)
        await scope.enter_async_context(application_database_pools())
        current = await asyncio.to_thread(create_service)
        handoff_spec = spec_from_file_location(
            "company_agent_role_handoff", source.with_name("role_handoff.py")
        )
        handoff = module_from_spec(handoff_spec)
        handoff_spec.loader.exec_module(handoff)
        handoff.install(current)
        if os.environ.get("RUST_EIP_BIN_DIR") or os.environ.get(
            "RUST_EIP_DOCUMENT_LIBRARY"
        ):
            import company_agent

            host = (
                Path(company_agent.__file__).resolve().parent.parent
                / "rust_codes"
                / "crates"
                / "eip-workbench"
                / "host"
            )
            host = host.resolve(strict=True)
            sys.path.insert(
                0, str(host)
            )  # Stock Pipe imports its native runtime lazily.
            import native_document_pipe

            native_document_pipe.install_background()
        workflow = WorkflowResources(WorkflowSettings.from_environment())
        scope.enter_context(workflow.bind())
        scope.enter_context(application_jobs(current))
        config = mcp_policy()
        if config is not None:
            # The confirmed job revalidates owner, grants and workspace from the DB.
            # Only the network-facing authority needs credentials for OAuth introspection.
            class AnalysisPolicy:
                @staticmethod
                def from_environment():
                    return config

            analysis.Configuration = AnalysisPolicy
            scope.callback(
                current.register_job_handler("mcp_analysis", analysis.execute)
            )
        current.document_outputs = OutputCatalog(workflow.outputs).files_for_jobs
        if current.mcp_servers:
            from open_webui.main import app

            current.external_tools = await scope.enter_async_context(
                external_tools_connection(app, current.mcp_servers)
            )
        await serve(current, DOCUMENTS.limit, reader, transport.model_job, config)


if __name__ == "__main__":
    try:
        with tempfile.TemporaryDirectory(
            prefix="company-agent-worker-"
        ) as private_static:
            os.environ["STATIC_DIR"] = private_static
            asyncio.run(main())
    except Exception as error:  # noqa: BLE001 -- report only the exception type on the control pipe
        event("fatal", error=type(error).__name__)
        sys.exit(1)
