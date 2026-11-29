"""Exercise WebUI application composition with a separately owned dispatcher lease."""

import asyncio
from contextlib import asynccontextmanager
from types import SimpleNamespace
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[4]
sys.path[:0] = [str(ROOT), str(ROOT / "rust_codes/crates/eip-workbench/host")]
from external_agent_worker import ExternalWorkerLifespan
from examples.shared.runtime.jobs import service


async def scenario():
    events = []
    current = SimpleNamespace(document_outputs=None, task=None)

    @asynccontextmanager
    async def host(app):
        assert service() is current and app.state.job_service is current
        app.state.workflow = SimpleNamespace(outputs=object())
        events.append("host")
        yield
        events.append("closed")

    @asynccontextmanager
    async def integration(app, jobs):
        assert jobs is current and callable(jobs.document_outputs)
        events.append("integration")
        yield
        events.append("cleanup")

    app = SimpleNamespace(state=SimpleNamespace(job_integrations=[integration]))
    async with ExternalWorkerLifespan(host, lambda: current).run(app):
        assert service() is current and current.task is None
    assert events == ["host", "integration", "cleanup", "closed"]
    assert not hasattr(app.state, "job_service")
    print(
        "WebUI hosted its resource ABI and integrations while reserving the dispatcher lease exclusively for the external worker."
    )


if __name__ == "__main__":
    asyncio.run(scenario())
