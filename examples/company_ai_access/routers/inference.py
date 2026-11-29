"""Authenticated model routes; transport owns upstream HTTP and streaming."""
from __future__ import annotations

import re

from fastapi import APIRouter
from fastapi import Depends
from fastapi import Request

import examples.company_ai_access.protocols.responses as _responses_imports
from examples.company_ai_access.errors import error
from examples.company_ai_access.protocols.chat import ANTIGRAVITY_BASE_PATH
from examples.company_ai_access.protocols.chat import envelope as chat_envelope
from examples.company_ai_access.protocols.messages import envelope as message_envelope
from examples.company_ai_access.routers.dependencies import client_ip
from examples.company_ai_access.routers.dependencies import limited_json
from examples.company_ai_access.routers.dependencies import require_inference_network
from examples.company_ai_access.routers.dependencies import service
from examples.company_ai_access.routers.dependencies import validate_inference_query


def inference_router():
    router = APIRouter(prefix='/company-ai', dependencies=[Depends(require_inference_network)])

    async def authenticated(request, *, antigravity=False, refresh_models=False):
        state = service(request)
        await state.throttle('inference', client_ip(request), 300, 60)
        validate_inference_query(request)
        authorization = request.headers.get('authorization', '')
        raw = authorization[7:] if authorization.startswith('Bearer ') else request.headers.get('x-api-key', '')
        if not raw or len(raw) > 256:
            raise error(401, 'ai_access_invalid_key')
        if antigravity:
            return raw, await state.authorize_antigravity(raw, refresh_models=refresh_models)
        return raw, await state.authorize(raw)

    @router.get('/v1/models')
    async def models(request: Request):
        await authenticated(request)
        state = service(request)
        return {
            'object': 'list',
            'has_more': False,
            'mcp': state.settings.mcp_policy,
            'data': [
                {
                    'id': name,
                    'object': 'model',
                    'display_name': name,
                    'created_at': '2026-01-01T00:00:00Z',
                }
                for name in state.settings.models
            ],
        }

    @router.get('/v1/codex/install-policy')
    async def codex_install_policy(request: Request):
        # LAN/VPN gate applies, but no device key is needed to install the CLI
        # before approval. Never disclose identity, credentials or a catalog.
        validate_inference_query(request)
        settings = service(request).settings
        return {
            'allowed': True,
            'codex_enabled': bool(settings.codex_models),
            'codex_release': settings.codex_release or None,
        }

    @router.get('/v1/codex/config')
    async def codex_config(request: Request):
        _, device = await authenticated(request)
        settings = service(request).settings
        if not settings.codex_models:
            raise error(503, 'ai_access_codex_not_enabled')
        if not device.get('codex_enabled', False):
            raise error(403, 'ai_access_codex_enrollment_required')
        models = settings.codex_models
        catalog = settings.codex_catalog
        # The signed 1.2.3 Windows launcher only accepts this exact catalog.
        # Limit its install response while leaving explicit CLI selections available.
        legacy = ('gemini-3.8-flash', 'gemini-3.5-flash-lite', 'gemini-4-argon')
        if request.headers.get('X-Company-AI-Catalog-Version') != '2' and models[:len(legacy)] == legacy:
            models = legacy
            catalog = {**catalog, 'models': catalog['models'][:len(legacy)]}
        return {
            'models': list(models),
            'default_model': settings.codex_models[0],
            'release': settings.codex_release,
            'catalog': catalog,
            'base_url': settings.origin + '/company-ai/v1',
            'mcp': settings.mcp_policy,
        }

    @router.post('/v1/responses')
    async def responses(request: Request):

        raw, device = await authenticated(request)
        state = service(request)
        if not state.settings.codex_models:
            raise error(503, 'ai_access_codex_not_enabled')
        if not device.get('codex_enabled', False):
            raise error(403, 'ai_access_codex_enrollment_required')
        value = await limited_json(request)
        if value.get('model') not in state.settings.codex_models:
            raise error(403, 'ai_access_model_not_allowed')
        body = _responses_imports.envelope(value)
        body['user'] = device['subject']
        return await request.app.state.company_ai_inference.forward(request, raw, device, body, '/v1/responses')

    @router.get('/v1/antigravity/config')
    async def antigravity_config(request: Request):
        _, device = await authenticated(request, antigravity=True, refresh_models=True)
        settings = service(request).settings
        models = [model for model in settings.models if model in device['antigravity_models']]
        return {
            'base_url': settings.origin + ANTIGRAVITY_BASE_PATH,
            'wire_protocol': 'openai',
            'models': models,
            'default_model': models[0],
        }

    @router.post('/v1/chat/completions')
    @router.post('/v1/antigravity/v1/chat/completions')
    async def chat_completions(request: Request):
        raw, device = await authenticated(request, antigravity=True)
        value = await limited_json(request)
        model = value.get('model')
        if model not in service(request).settings.models or model not in device['antigravity_models']:
            raise error(403, 'ai_access_model_not_allowed')
        body = chat_envelope(value)
        body['user'] = device['subject']
        return await request.app.state.company_ai_inference.forward(request, raw, device, body, '/v1/chat/completions')

    @router.post('/v1/antigravity/v1beta:{method}')
    async def antigravity_metrics(request: Request, method: str):
        await authenticated(request)
        if not re.fullmatch('[A-Za-z][A-Za-z0-9]{0,79}', method):
            raise error(404, 'ai_access_path_not_allowed')
        # Google specifies an empty success for background v1beta RPCs. The
        # gateway does not store or send telemetry to LiteLLM or providers.
        await limited_json(request, allow_empty=True)
        return {}

    @router.post('/v1/messages')
    @router.post('/v1/messages/count_tokens')
    async def messages(request: Request):
        raw, device = await authenticated(request)
        state = service(request)
        value = await limited_json(request)
        if value.get('model') not in state.settings.models:
            raise error(403, 'ai_access_model_not_allowed')
        body = message_envelope(value)
        path = '/v1/messages/count_tokens' if request.url.path.endswith('/count_tokens') else '/v1/messages'
        return await request.app.state.company_ai_inference.forward(request, raw, device, body, path)

    return router
