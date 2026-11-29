"""Antigravity's native wire protocol, employee attribution and existing devices."""
from __future__ import annotations

import asyncio
import json
from dataclasses import replace
from unittest.mock import AsyncMock
from unittest.mock import patch

import httpx
from fastapi import FastAPI
from fastapi import HTTPException

from examples.company_ai_access.adapters.upstream import LiteLLM
from examples.company_ai_access.routers.assets import assets_router
from examples.company_ai_access.routers.inference import inference_router
from examples.company_ai_access.services.inference import InferenceProxy
from tests.test_company_ai_access import Fixture


class AntigravityAPI(Fixture):
    async def asyncSetUp(self):
        await super().asyncSetUp()
        self.settings = replace(self.settings, models=('gemini-test', 'claude-test'))
        self.service.settings = self.settings
        self.ready = await self.enroll()
        self.path = '/company-ai/v1/antigravity/v1/chat/completions'
        self.config = '/company-ai/v1/antigravity/config'
        self.headers = {'authorization': 'Bearer ' + self.ready['key']}
        self.chat = {'model': 'gemini-test', 'messages': [{'role': 'user', 'content': 'hello'}]}
        self.calls = []
        self.info = {
            'key_alias': 'company-ai-test-' + self.ready['device_id'],
            'metadata': {
                'company_ai_device': self.ready['device_id'],
                'company_ai_subject': 'alice',
                'company_ai_environment': 'test',
            },
            'allowed_routes': self.settings.inference_routes,
            'models': list(self.settings.models),
        }
        self.status = 200
        self.info_status = 200
        self.sse = b'data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1"}]}}]}\n\ndata: [DONE]\n\n'

        def upstream(request):
            self.calls.append(request)
            if request.url.path == '/key/info':
                return httpx.Response(self.info_status, json={'info': self.info})
            body = json.loads(request.content)
            if request.url.path == '/key/update':
                if self.status == 200:
                    self.info.update(allowed_routes=body['allowed_routes'])
                return httpx.Response(self.status, json={})
            if self.status != 200:
                return httpx.Response(self.status, json={'error': {'type': 'budget_exceeded', 'message': 'private'}})
            if body.get('stream'):
                return httpx.Response(200, headers={'content-type': 'text/event-stream'}, content=self.sse)
            return httpx.Response(200, json={'choices': [{'message': {'role': 'assistant', 'content': 'ok'}}]})

        upstream_client = httpx.AsyncClient(transport=httpx.MockTransport(upstream))
        self.addAsyncCleanup(upstream_client.aclose)
        self.app = FastAPI()
        self.app.state.company_ai_access = self.service
        self.app.state.company_ai_inference = InferenceProxy(self.settings, upstream_client)
        self.service.litellm = LiteLLM(self.settings, upstream_client)
        self.app.include_router(inference_router())
        self.app.include_router(assets_router())
        self.client = httpx.AsyncClient(transport=httpx.ASGITransport(app=self.app), base_url=self.settings.origin)
        self.addAsyncCleanup(self.client.aclose)

    async def test_unary_and_streaming_with_local_tools(self):
        headers = {
            **self.headers,
            'user-agent': 'antigravity/2.15',
            'x-goog-api-client': 'agy/2.15',
            'x-litellm-customer-id': 'wrong',
        }
        calls = [
            {
                'id': 'call_1',
                'type': 'function',
                'function': {'name': 'read', 'arguments': '{}'},
                'extra_content': {'google': {'thought_signature': 'sig'}},
            },
        ]
        messages = [
            *self.chat['messages'],
            {
                'role': 'assistant',
                'content': 'reading',
                'tool_calls': calls,
                'provider_specific_fields': {'thought_signatures': ['text-sig']},
            },
            {'role': 'tool', 'tool_call_id': 'call_1', 'content': 'text'},
        ]
        body = {
            'model': 'gemini-test',
            'messages': messages,
            'tools': [{'type': 'function', 'function': {'name': 'read'}}],
            'tool_choice': 'auto',
            'user': 'wrong',
            'metadata': {'user_id': 'wrong'},
            'api_base': 'bad',
            'extra_headers': {'Authorization': 'wrong'},
            'stream_options': {'include_usage': True},
        }
        for stream in (False, True):
            response = await self.client.post(self.path, headers=headers, json={**body, 'stream': stream})
            self.assertEqual(response.status_code, 200, response.text)
            if stream:
                self.assertEqual(response.content, self.sse)
                self.assertEqual(response.headers['x-accel-buffering'], 'no')
            else:
                self.assertEqual(response.json()['choices'][0]['message']['content'], 'ok')
            request = self.calls[-1]
            self.assertEqual(request.url.path, '/v1/chat/completions')
            self.assertEqual(request.headers['authorization'], self.headers['authorization'])
            self.assertEqual(request.headers['x-litellm-customer-id'], 'alice')
            forwarded = json.loads(request.content)
            self.assertEqual(forwarded['messages'], messages)
            self.assertEqual(forwarded['user'], 'alice')
            self.assertEqual(forwarded['metadata'], {'user_id': 'alice'})
            self.assertEqual(forwarded['litellm_metadata'], {'user': 'alice'})
            self.assertEqual(
                forwarded['extra_headers'], {'user-agent': 'antigravity/2.15', 'x-goog-api-client': 'agy/2.15'},
            )
            self.assertNotIn('api_base', forwarded)

    async def test_legacy_device_migrates_once_preserving_granted_models_and_routes(self):
        device = await self.store.get('device', self.ready['device_id'])
        device.pop('antigravity_models')
        await self.store.put('device', device)
        self.info.update(
            models=['claude-test'], allowed_routes=['/v1/models', '/v1/messages', '/v1/messages/count_tokens'],
        )
        old = list(self.info['allowed_routes'])
        self.status = 503
        response = await self.client.get(self.config, headers=self.headers)
        self.assertEqual(response.status_code, 503)
        self.assertNotIn('antigravity_models', await self.store.get('device', device['id']))
        self.status = 200
        response = await self.client.get(self.config, headers=self.headers)
        self.assertEqual(
            response.json(),
            {
                'base_url': self.settings.origin + '/company-ai/v1/antigravity',
                'wire_protocol': 'openai',
                'models': ['claude-test'],
                'default_model': 'claude-test',
            },
        )
        self.assertEqual(
            json.loads(self.calls[-1].content),
            {'key': self.ready['key'], 'allowed_routes': [*old, '/v1/chat/completions']},
        )
        self.calls.clear()
        self.assertEqual((await self.client.post(self.path, headers=self.headers, json=self.chat)).status_code, 403)
        ok = await self.client.post(self.path, headers=self.headers, json={**self.chat, 'model': 'claude-test'})
        self.assertEqual(ok.status_code, 200)
        self.assertEqual([r.url.path for r in self.calls], ['/v1/chat/completions'])
        self.calls.clear()
        await self.client.get(self.config, headers=self.headers)
        self.assertEqual([r.url.path for r in self.calls], ['/key/info'])

    async def test_inactive_keys_never_offer_models_or_regenerate_during_provisioning(self):
        owned = {**self.info, 'allowed_routes': ['/v1/models', '/v1/messages', '/v1/messages/count_tokens']}
        device = {'id': self.ready['device_id'], 'subject': 'alice'}
        for archived in (
            {'status': 'deleted', 'blocked': False},
            {'status': 'expired'},
            {'status': 'revoked'},
            {'blocked': True},
            {'deleted_at': '2025-01-01T00:00:00Z'},
            {'expires': '2025-01-01T08:00:00+08:00'},
            {'status': 'active', 'expires': '2025-01-01T00:00:00'},
        ):
            with self.subTest(archived=archived):
                self.info = {**owned, **archived}
                self.calls.clear()
                reply = await self.client.get(self.config, headers=self.headers)
                self.assertEqual((reply.status_code, reply.json()['detail']['code']), (401, 'ai_access_invalid_key'))
                with self.assertRaises(HTTPException) as failed:
                    await self.service.litellm.ensure_key(device, self.ready['key'])
                self.assertEqual(failed.exception.status_code, 401)
                self.assertEqual([r.url.path for r in self.calls], ['/key/info', '/key/info'])

    async def test_active_status_and_legacy_key_info_are_both_supported(self):
        owned = dict(self.info)
        for info in ({'status': 'active', 'blocked': False}, {'expires': '2099-12-31T00:00:00Z'}, {}):
            self.info = {**owned, **info}
            self.calls.clear()
            reply = await self.client.get(self.config, headers=self.headers)
            self.assertEqual(reply.status_code, 200)
            self.assertEqual(reply.json()['models'], list(self.settings.models))
            self.assertEqual([r.url.path for r in self.calls], ['/key/info'])
        for self.info_status, expected in ((400, 503), (401, 503), (404, 401), (500, 503)):
            self.calls.clear()
            reply = await self.client.get(self.config, headers=self.headers)
            self.assertEqual(reply.status_code, expected)
            self.assertEqual([r.url.path for r in self.calls], ['/key/info'])

    async def test_unowned_or_unexpected_key_is_never_repaired(self):
        owned = dict(self.info)
        for overrides in (
            {'key_alias': 'other', 'status': 'deleted'},
            {'status': 'unknown'},
            {'expires': 'invalid'},
            {'allowed_routes': ['llm_api_routes']},
            {'models': []},
            {'metadata': {**owned['metadata'], 'company_ai_subject': 'bob'}},
        ):
            self.info = {**owned, **overrides}
            self.calls.clear()
            self.assertIn((await self.client.get(self.config, headers=self.headers)).status_code, (403, 503))
            self.assertEqual([r.url.path for r in self.calls], ['/key/info'])

    async def test_slow_policy_lookup_does_not_delay_requests_or_overwrite_revocation(self):
        started = asyncio.Event()
        resume = asyncio.Event()

        async def slow_lookup(device, raw):
            started.set()
            await resume.wait()
            return ['gemini-test']

        with (
            patch.object(self.service.litellm, 'antigravity_models', side_effect=slow_lookup),
            patch.object(
                self.service.litellm,
                'block',
                new_callable=AsyncMock,
            ),
        ):
            pending = asyncio.create_task(self.client.get(self.config, headers=self.headers))
            try:
                await asyncio.wait_for(started.wait(), timeout=2)
                reply = await asyncio.wait_for(
                    self.client.get('/company-ai/v1/models', headers=self.headers), timeout=2,
                )
                self.assertEqual(reply.status_code, 200)
                await asyncio.wait_for(self.service.revoke('alice', self.ready['device_id']), timeout=2)
            finally:
                resume.set()
                response = await pending
            self.assertEqual(response.status_code, 401)
        self.assertEqual((await self.store.get('device', self.ready['device_id']))['status'], 'revoked')

    async def test_denials_telemetry_and_budget(self):
        for fields, status in [
            ({'model': 'other'}, 403),
            ({'tools': [{'type': 'web_search'}]}, 400),
            ({'tool_choice': {'type': 'mcp'}}, 400),
            ({'messages': []}, 400),
            (
                {
                    'messages': [
                        {
                            'role': 'user',
                            'content': [{'type': 'image_url', 'image_url': {'url': 'https://example.com/a'}}],
                        },
                    ],
                },
                400,
            ),
        ]:
            response = await self.client.post(self.path, headers=self.headers, json={**self.chat, **fields})
            self.assertEqual(response.status_code, status)
        metrics = '/company-ai/v1/antigravity/v1beta:recordMetrics'
        self.assertEqual((await self.client.post(metrics, headers=self.headers)).json(), {})
        self.assertEqual((await self.client.get(self.config)).status_code, 401)
        for filename in ('Get-CompanyAIKey.ps1', 'Setup-CompanyAI.ps1', 'private.json'):
            self.assertEqual((await self.client.get('/company-ai/v1/antigravity/' + filename)).status_code, 404)
        self.assertEqual((await self.client.post(metrics)).status_code, 401)
        self.assertEqual((await self.client.post(self.path, json=self.chat)).status_code, 401)
        self.assertEqual((await self.client.post(self.path + '?key=x', headers=self.headers)).status_code, 400)
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=self.app, client=('203.0.113.1', 5)), base_url=self.settings.origin,
        ) as external:
            for path in (self.path, metrics):
                self.assertEqual((await external.post(path, headers=self.headers, json=self.chat)).status_code, 403)
        self.assertFalse(self.calls)
        self.status = 429
        response = await self.client.post(self.path, headers=self.headers, json=self.chat)
        self.assertEqual(response.status_code, 429)
        self.assertEqual(response.json()['detail']['code'], 'ai_access_budget_exceeded')
        self.assertNotIn('private', response.text)
