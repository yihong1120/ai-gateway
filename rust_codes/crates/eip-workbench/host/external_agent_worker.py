"""Keep the WebUI service ABI available when the separate Rust process owns job dispatch."""

import asyncio
from contextlib import AsyncExitStack, asynccontextmanager


from company_agent.api.lifespan import ServiceLifespan
from examples.official_document_workflow.application.output_catalog import OutputCatalog
from examples.shared.runtime.jobs import application_jobs


class ExternalWorkerLifespan(ServiceLifespan):
    @asynccontextmanager
    async def run(self, app):
        current = await asyncio.to_thread(self.factory)
        app.state.job_service = current
        try:
            with application_jobs(current):
                async with self.original(app), AsyncExitStack() as stack:
                    workflow = getattr(app.state, "workflow", None)
                    if workflow is not None and current.document_outputs is None:
                        current.document_outputs = OutputCatalog(
                            workflow.outputs
                        ).files_for_jobs
                    for integration in getattr(app.state, "job_integrations", ()):
                        await stack.enter_async_context(integration(app, current))
                    yield
        finally:
            del app.state.job_service


def install():
    from company_agent.api import router

    router.ServiceLifespan = ExternalWorkerLifespan
