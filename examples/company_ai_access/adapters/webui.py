"""Opt-in installation into the existing Open WebUI host."""
from __future__ import annotations

from contextlib import asynccontextmanager

import httpx
from fastapi import APIRouter
from fastapi import HTTPException
from fastapi import Request
from fastapi.responses import JSONResponse

import examples.company_ai_access.routers.dependencies as _dependencies_imports
import examples.shared.runtime.installation as _installation_imports
from .bridge import BridgeClient
from .bridge import BridgeSettings
from examples.company_ai_access.errors import error
from examples.company_ai_access.protocols.chat import ANTIGRAVITY_BASE_PATH
from examples.company_ai_access.protocols.chat import attribution_headers
from examples.company_ai_access.protocols.chat import CHAT_COMPLETION_PATHS
from examples.company_ai_access.routers.assets import assets_router
from examples.company_ai_access.services.inference import stream_response
from examples.shared.runtime.modules import ModuleReference

_webui_auth = ModuleReference('open_webui.utils.auth')


def install_webui(app):
    with _installation_imports.install_once(app, 'company_ai_installed') as installing:
        if not installing:
            return
        get_optional_verified_user_from_request = _webui_auth.attribute('get_optional_verified_user_from_request')

        router = APIRouter()

        @router.api_route('/api/company-ai/{suffix:path}', methods=['GET', 'POST'])
        @router.api_route('/company-ai/v1/{suffix:path}', methods=['GET', 'POST'])
        async def bridge(request: Request, suffix: str):
            client = getattr(app.state, 'company_ai_bridge', None)
            if client is None:
                raise error(503, 'ai_access_not_configured')
            headers = {
                'X-Company-AI-Client-IP': request.client.host if request.client else '',
            }
            native = request.url.path in {
                '/api/company-ai/device/start',
                '/api/company-ai/device/poll',
                '/api/company-ai/device/ack',
            }
            telemetry = request.url.path.startswith(ANTIGRAVITY_BASE_PATH + '/v1beta:')
            inference = request.url.path.startswith('/company-ai/v1/')
            if not native and not inference:
                # Use the host's normal session, including revocation checks. The
                # bridge never accepts a caller-supplied subject/admin assertion.
                if request.headers.get('authorization', '').startswith('Bearer sk-') or request.cookies.get(
                    'token', '',
                ).startswith('sk-'):
                    raise error(401, 'ai_access_browser_login_required')
                user = await get_optional_verified_user_from_request(request)
                if user is None:
                    raise error(401, 'ai_access_login_required')
                subject = ((user.oauth or {}).get('oidc') or {}).get('sub')
                if user.role not in {'user', 'admin'} or not isinstance(subject, str) or not subject:
                    raise error(403, 'ai_access_oidc_required')
                headers['X-Company-AI-Subject'] = subject
                headers['X-Company-AI-Admin'] = '1' if user.role == 'admin' else '0'
            for name in (
                'origin',
                'sec-fetch-site',
                'x-company-ai-action',
                'content-type',
                'anthropic-version',
                'anthropic-beta',
            ):
                if name in request.headers:
                    headers[name] = request.headers[name]
            if inference:
                for name in ('authorization', 'x-api-key'):
                    if name in request.headers:
                        headers[name] = request.headers[name]
            if request.url.path in CHAT_COMPLETION_PATHS:
                headers.update(attribution_headers(request.headers))
            body = None
            if request.method == 'POST':
                body = await _dependencies_imports.limited_json(
                    request,
                    8 * 1024 * 1024 if inference else 16000,
                    allow_empty=not inference or telemetry,
                )
            if inference:
                # Claude Code's beta SDK appends this fixed hint. Validate it at
                # both trust boundaries, then omit it from the upstream URL.
                _dependencies_imports.validate_inference_query(request)
            elif request.scope.get('query_string', b''):
                # Control/device flow queries still cannot carry credentials.
                raise error(400, 'ai_access_query_not_allowed')
            upstream = await client.send(request.method, request.url.path, headers, body)

            return stream_response(
                upstream, {'Retry-After': upstream.headers['retry-after']} if 'retry-after' in upstream.headers else {},
            )

        # The fixed Antigravity launcher path lives under the native API prefix.
        # Serve this local file before matching the general /v1/ bridge.
        routes = [*assets_router().routes, *router.routes]
        app.router.routes[0:0] = routes
        original = app.router.lifespan_context

        @asynccontextmanager
        async def lifespan(app):
            async with original(app):
                settings = BridgeSettings.from_environment()
                app.state.company_ai_bridge = None
                if settings is None:
                    yield
                else:
                    async with httpx.AsyncClient(trust_env=False, follow_redirects=False) as transport:
                        app.state.company_ai_bridge = BridgeClient(settings, transport)
                        try:
                            yield
                        finally:
                            app.state.company_ai_bridge = None

        app.router.lifespan_context = lifespan

        @app.middleware('http')
        async def private(request: Request, call_next):
            if request.url.path.startswith(('/api/company-ai/', '/company-ai/')):
                client = getattr(app.state, 'company_ai_bridge', None)
                if client is None:
                    response = JSONResponse({'detail': {'code': 'ai_access_not_configured'}}, status_code=503)
                else:
                    try:
                        await client.check_network(request.client.host if request.client else '')
                    except HTTPException as failure:
                        response = JSONResponse({'detail': failure.detail}, status_code=failure.status_code)
                    else:
                        response = await call_next(request)
                response.headers.update(
                    {
                        'Cache-Control': 'no-store',
                        'Referrer-Policy': 'no-referrer',
                        'X-Content-Type-Options': 'nosniff',
                    },
                )
            else:
                response = await call_next(request)
            return response
