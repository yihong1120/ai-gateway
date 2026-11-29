"""Compose WebUI identity, shared services, browser routes and MCP lifetime."""
from __future__ import annotations

from contextlib import asynccontextmanager

import httpx
from fastapi import HTTPException
from starlette.routing import Route

import examples.official_document_workflow.runtime as _runtime_imports
from .analysis import execute
from .backend import check_store
from .backend import endpoint
from .company import Resources
from company_mcp.authentication import AuthorizationUnavailable
from company_mcp.authentication import Verifier
from company_mcp.config import BACKEND_PATH
from company_mcp.config import Configuration
from examples.identity.adapters.webui_subject import active_user_for_subject
from examples.shared.runtime.installation import install_once
from examples.shared.runtime.modules import ModuleReference

_mcp_browser = ModuleReference('company_mcp.browser')


async def webui_owner(subject):
    try:
        user = await active_user_for_subject(subject)
    except HTTPException:
        raise AuthorizationUnavailable('Company authorization is unavailable.') from None
    return user['id'] if user else None


class BackendResources:
    def __init__(self, configuration, current):
        self.configuration, self.current = configuration, current

    def __call__(self):
        return Resources(
            self.configuration, self.current.queue.store, _runtime_imports.current_resources,
            queue=self.current.queue, identity=self.current.identity,
        )

    async def ready(self):
        if self.current.task is None or self.current.task.done():
            raise RuntimeError('Resource worker is unavailable.')
        await check_store(self.current.queue.store)


class BackendIntegration:
    def __init__(self, configuration):
        self.configuration = configuration

    @asynccontextmanager
    async def __call__(self, host, current):
        remove_handler = current.register_job_handler('mcp_analysis', execute)
        try:
            if self.configuration is None:
                yield
                return
            async with httpx.AsyncClient(trust_env=False, follow_redirects=False) as client:
                verifier = Verifier(self.configuration, client, resolve_owner=webui_owner)
                resources = BackendResources(self.configuration, current)
                host.state.company_mcp = (self.configuration, resources)
                route = Route(
                    BACKEND_PATH, endpoint(
                        self.configuration, verifier, resources,
                        ready=resources.ready,
                    ), methods=['POST'],
                )
                host.router.routes.insert(0, route)
                try:
                    yield
                finally:
                    host.router.routes.remove(route)
                    del host.state.company_mcp
        finally:
            remove_handler()


def install(app):
    with install_once(app, 'company_mcp_installed') as installing:
        if installing:
            _install(app)


def _install(app):
    router = _mcp_browser.attribute('router')

    configuration = Configuration.from_environment()
    app.router.routes[0:0] = router.routes
    app.state.job_integrations = (*getattr(app.state, 'job_integrations', ()), BackendIntegration(configuration))
