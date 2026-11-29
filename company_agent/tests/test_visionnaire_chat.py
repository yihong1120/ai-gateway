"""Exercise the chat HTTP contract with the WebUI host and a disposable job schema."""
from __future__ import annotations

import asyncio
import os
import subprocess
import sys
import tempfile
import unittest
from importlib.util import find_spec
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock
from unittest.mock import patch
from uuid import uuid4

import httpx
from fastapi import FastAPI
from fastapi import HTTPException
from fastapi import Request

from company_agent.api import visionnaire_identity
from company_agent.api import visionnaire_store
from company_agent.api.chat import publish_job
from company_agent.api.queue import WorkQueue
from company_agent.api.service import Service
from company_agent.api.visionnaire_identity import visionnaire_user
from company_agent.evals.sandbox import isolated_schemas
from company_agent.evals.sandbox import make_state_directory
from company_agent.runtime.models import gateway_for_verified_user
from examples.shared.runtime.jobs import application_jobs
from examples.shared.runtime.modules import ModuleReference


class VisionnaireChatTests(unittest.TestCase):
    @unittest.skipUnless(find_spec('open_webui'), 'Requires Open WebUI')
    def test_owned_chat_http_contract(self):
        dsn = os.getenv('COMPANY_AGENT_TEST_DATABASE_URL')
        if not dsn:
            self.skipTest('Set COMPANY_AGENT_TEST_DATABASE_URL for real PostgreSQL tests')
        with tempfile.TemporaryDirectory() as directory:
            (Path(directory) / 'frontend' / 'static').mkdir(parents=True)
            # The host binds its database on import. Start it with only disposable
            # configuration and run the same app routes used by the BFF.
            result = subprocess.run(
                [sys.executable, '-m', 'company_agent.tests.test_visionnaire_chat'],
                cwd=Path(__file__).resolve().parents[2], capture_output=True, text=True, timeout=120,
                env={
                    'PATH': os.environ['PATH'], 'DATA_DIR': directory, 'XDG_CACHE_HOME': f'{directory}/cache',
                    'FRONTEND_BUILD_DIR': f'{directory}/frontend', 'STATIC_DIR': f'{directory}/static',
                    'DATABASE_URL': f'sqlite:///{directory}/webui.db', 'WEBUI_AUTH': 'False',
                    'WEBUI_SECRET_KEY': uuid4().hex,
                    'ENABLE_DB_MIGRATIONS': 'False', 'OFFLINE_MODE': 'True',
                    'ENABLE_PERSISTENT_CONFIG': 'False',
                    'COMPANY_AGENT_TEST_DATABASE_URL': dsn,
                },
            )
        self.assertEqual(result.returncode, 0, (result.stdout + result.stderr)[-6000:])

    async def exercise(self):
        router = ModuleReference('company_agent.api.visionnaire').attribute('router')
        chats, chat = visionnaire_store._chats.attributes('Chats', 'Chat')
        engine = visionnaire_store._db.attribute('async_engine')
        async with engine.begin() as connection:
            for table in (chat, visionnaire_store._messages.attribute('ChatMessage'), visionnaire_store._files.attribute('File')):
                await connection.run_sync(table.__table__.create)

        async def identity(request: Request):
            owner = request.headers.get('x-test-user')
            if owner not in {'alice', 'bob'}:
                raise HTTPException(401)
            return {
                'id': owner, 'name': owner, 'email': owner + '@example.test', 'role': 'user',
                'oauth': {'oidc': {'sub': 'sub-' + owner}},
            }

        def model(user):
            def unexpected(_request):
                raise AssertionError('Viewing and submitting jobs must not invoke a model')
            return gateway_for_verified_user(user, 'https://model.test/v1', 'test-only', 'model', httpx.MockTransport(unexpected))

        app = FastAPI()
        app.include_router(router)
        app.dependency_overrides[visionnaire_user] = identity
        directory = Path(os.environ['DATA_DIR'])
        state = directory / 'agent-state'
        make_state_directory(state)
        queue = WorkQueue(state, directory / 'agent-sources')
        current = Service(queue, identity=None, model_factory=model, settings_factory=None)
        transport = httpx.ASGITransport(app=app)
        policy = SimpleNamespace(
            ENABLE_FUNCTIONS=True, BYPASS_MODEL_ACCESS_CONTROL=False,
            BYPASS_ADMIN_ACCESS_CONTROL=False, check_model_access=AsyncMock(),
        )
        pipe = SimpleNamespace(is_active=True, type='pipe')
        with (
            application_jobs(current),
            patch.object(chats, 'require_chat_creation_permission', new_callable=AsyncMock),
            patch.object(visionnaire_identity, '_model_access', SimpleNamespace(load=lambda: policy)),
            patch.object(visionnaire_identity, '_functions') as functions,
            patch.object(visionnaire_identity, '_models') as models,
        ):
            functions.attribute.return_value.get_function_by_id = AsyncMock(return_value=pipe)
            models.attribute.return_value.get_model_by_id = AsyncMock(return_value=SimpleNamespace(is_active=True))
            async with httpx.AsyncClient(transport=transport, base_url='https://test/api/visionnaire/chat/v1/') as client:
                async def call(method, path, expected, owner='alice', **kwargs):
                    response = await client.request(method, path, headers={'x-test-user': owner}, **kwargs)
                    self.assertEqual(response.status_code, expected, response.text)
                    return response

                await call('GET', 'chats', 401, owner='')
                room = (await call('POST', 'chats', 201, json={'title': '案件'})).json()['id']
                other = (await call('POST', 'chats', 201, owner='bob', json={})).json()['id']
                rooms = (await call('GET', 'chats', 200)).json()['chats']
                self.assertEqual([item['id'] for item in rooms], [room])
                initial = {'request_id': str(uuid4()), 'content': '尚未核准'}
                policy.check_model_access.side_effect = Exception('Model not found')
                await call('POST', 'chats', 403, json={})
                await call('POST', f'chats/{room}/attachments', 403, files={'file': ('denied.txt', b'x')})
                await call('POST', f'chats/{room}/messages', 403, json=initial)
                policy.check_model_access.side_effect = None
                pipe.is_active = False
                await call('POST', f'chats/{room}/messages', 503, json=initial)
                pipe.is_active = True
                self.assertEqual((await call('GET', f'chats/{room}', 200)).json()['messages'], [])
                self.assertEqual(queue.list('alice'), [])
                await call('GET', f'chats/{room}', 404, owner='bob')
                await call('POST', f'chats/{room}/attachments', 404, owner='bob', files={'file': ('f.txt', b'data')})
                await call('POST', f'chats/{room}/attachments', 422, files={'file': ('f.exe', b'data')})
                sent = {'file': ('f.txt', b'synthetic text', 'text/plain')}
                attachment = (await call('POST', f'chats/{room}/attachments', 201, files=sent)).json()
                self.assertEqual((attachment['name'], attachment['size']), ('f.txt', 14))

                data = {'request_id': str(uuid4()), 'content': '分析附件', 'attachment_ids': [attachment['id']]}
                path = f'chats/{room}/messages'
                await call('POST', path, 404, owner='bob', json=data)
                await call('POST', f'chats/{other}/messages', 404, owner='bob', json=data)
                second_room = (await call('POST', 'chats', 201, json={})).json()['id']
                await call('POST', f'chats/{second_room}/messages', 404, json=data)
                await call('POST', path, 422, json={**data, 'subject': 'sub-bob'})
                a, b = await asyncio.gather(call('POST', path, 202, json=data), call('POST', path, 202, json=data))
                receipt = a.json()
                self.assertEqual(b.json(), receipt)
                await call('POST', path, 409, json={**data, 'content': '不同問題'})
                self.assertEqual(receipt['chat_id'], room)
                job = receipt['job_id']
                row = queue.get('alice', job)
                self.assertEqual(
                    (row['owner'], row['subject'], row['request_id']),
                    ('alice', 'sub-alice', receipt['assistant_message_id']),
                )
                self.assertEqual(len(queue.list('alice')), 1)
                own = await call('POST', f'chats/{other}/messages', 202, owner='bob', json={**data, 'attachment_ids': []})
                bobs_job = own.json()['job_id']
                self.assertNotEqual(job, bobs_job)
                self.assertEqual(queue.get('bob', bobs_job)['subject'], 'sub-bob')
                await call('GET', f'jobs/{bobs_job}', 404)
                self.assertEqual((await call('GET', f'jobs/{job}', 200)).json()['status'], 'queued')
                await call('GET', f'jobs/{job}', 404, owner='bob')
                await call('POST', f'jobs/{job}/cancel', 404, owner='bob')
                detail = (await call('GET', f'chats/{room}', 200)).json()
                self.assertEqual(
                    [m['id'] for m in detail['messages']], [
                        receipt['user_message_id'], receipt['assistant_message_id'],
                    ],
                )
                self.assertEqual(detail['messages'][0]['attachment_ids'], [attachment['id']])

                own_job = queue.store.job('alice')
                artifact = queue.store.artifact('alice', own_job, '結果.txt', b'synthetic output')
                queue.store.finish('alice', own_job, 'done', {'answer': '已完成'})
                queue.update(job, engine_job=own_job, status='done')
                status = (await call('GET', f'jobs/{job}', 200)).json()
                file = status['files'][0]
                self.assertEqual(file['url'], '/bff/chat/v1/artifacts/' + artifact['id'])
                self.assertEqual((await call('GET', 'artifacts/' + artifact['id'], 200)).content, b'synthetic output')
                await call('GET', 'artifacts/' + artifact['id'], 404, owner='bob')
                await publish_job(queue, row, current._io)
                history = (await call('GET', f'chats/{room}', 200)).json()['messages']
                self.assertEqual(history[-1]['job_id'], job)
                self.assertTrue(history[-1]['done'])
                self.assertIn('已完成', history[-1]['content'])
                self.assertEqual((await call('POST', path, 202, json=data)).json(), receipt)
                again = (await call('POST', path, 202, json={**data, 'request_id': str(uuid4()), 'content': '繼續'})).json()['job_id']
                self.assertNotEqual(again, job)
                await call('POST', f'jobs/{again}/cancel', 200)
                self.assertEqual((await call('GET', f'jobs/{again}', 200)).json()['status'], 'cancelled')
        await engine.dispose()


if __name__ == '__main__':
    with isolated_schemas(os.environ['COMPANY_AGENT_TEST_DATABASE_URL']):
        asyncio.run(VisionnaireChatTests().exercise())
