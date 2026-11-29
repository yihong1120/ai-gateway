"""Signed access tokens and real subject lookups against isolated SQLite."""
from __future__ import annotations

import os
import time
import unittest
from types import SimpleNamespace
from unittest.mock import AsyncMock
from unittest.mock import patch

import httpx
import jwt
from cryptography.hazmat.primitives.asymmetric import rsa
from fastapi import Depends
from fastapi import FastAPI
from fastapi import HTTPException
from sqlalchemy import Column
from sqlalchemy import JSON
from sqlalchemy import MetaData
from sqlalchemy import String
from sqlalchemy import Table
from sqlalchemy.ext.asyncio import async_sessionmaker
from sqlalchemy.ext.asyncio import create_async_engine

from company_agent.api import visionnaire_identity
from company_agent.api.visionnaire_identity import _verifier
from company_agent.api.visionnaire_identity import visionnaire_user
from company_agent.api.visionnaire_identity import visionnaire_writer
from examples.identity.adapters import webui_subject


class VisionnaireIdentityTests(unittest.IsolatedAsyncioTestCase):
    issuer = 'https://identity.test/realms/visionnaire'
    audience = 'visionnaire-api'

    @classmethod
    def setUpClass(cls):
        cls.key = rsa.generate_private_key(public_exponent=65537, key_size=2048)

    async def asyncSetUp(self):
        app = FastAPI()
        self.discovery = self.issuer + '/.well-known/openid-configuration'
        app.state.oauth_manager = SimpleNamespace(get_server_metadata_url=lambda _: self.discovery)

        @app.get('/chat')
        async def chat(user=Depends(visionnaire_user)):
            return {'owner': user['id']}

        self.http = httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url='http://test')
        self.addAsyncCleanup(self.http.aclose)
        self.enterContext(patch.dict(os.environ, COMPANY_AGENT_VISIONNAIRE_AUDIENCE=self.audience))
        host_config = self.enterContext(patch.object(visionnaire_identity, '_config'))
        self.subject_claim = host_config.attribute.return_value.get = AsyncMock(return_value='sub')
        self.enterContext(
            patch.object(
                jwt.PyJWKClient, 'get_signing_key_from_jwt',
                return_value=SimpleNamespace(key=self.key.public_key()),
            ),
        )
        self.addCleanup(_verifier.cache_clear)
        self.verified = self.enterContext(patch.object(webui_subject, 'verified_user', new_callable=AsyncMock))
        self.verified.return_value = {'id': 'owner-a', 'role': 'user', 'oauth': {'oidc': {'sub': 'sub-a'}}}
        db = create_async_engine('sqlite+aiosqlite://')
        self.addAsyncCleanup(db.dispose)
        self.sessions = async_sessionmaker(db)
        schema = MetaData()
        self.users = Table('users', schema, Column('id', String, primary_key=True), Column('oauth', JSON))
        async with db.begin() as connection:
            await connection.run_sync(schema.create_all)
            await connection.execute(self.users.insert(), {'id': 'owner-a', 'oauth': {'oidc': {'sub': 'sub-a'}}})
        self.enterContext(
            patch.object(
                webui_subject, '_webui_users',
                SimpleNamespace(attribute=lambda _: self.users.c),
            ),
        )
        self.enterContext(patch.object(webui_subject, '_webui_db', SimpleNamespace(attribute=lambda _: self.sessions)))

    def token(self, *, key=None, **changes):
        now = int(time.time())
        return jwt.encode(
            {
                'iss': self.issuer, 'aud': self.audience, 'sub': 'sub-a', 'typ': 'Bearer',
                'iat': now, 'exp': now + 300, **changes,
            }, key or self.key, algorithm='RS256',
        )

    async def get(self, token):
        return await self.http.get(
            '/chat', headers={
                'Authorization': 'Bearer ' + token, 'X-Company-AI-Subject': 'attacker',
            },
        )

    async def test_active_link_uses_signed_subject_and_ignores_caller_claimed_owner(self):
        response = await self.get(self.token())
        self.assertEqual(response.status_code, 200)
        self.assertEqual(response.json(), {'owner': 'owner-a'})
        self.verified.assert_awaited_once_with('owner-a')

    async def test_requires_verified_access_token_for_this_issuer_and_audience(self):
        other = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        for changes in (
            {'iss': 'https://identity.test/realms/another'}, {'aud': 'another-api'},
            {'typ': 'ID'}, {'sub': ''}, {'exp': int(time.time()) - 1}, {'key': other},
        ):
            with self.subTest(changes=list(changes)):
                self.assertEqual((await self.get(self.token(**changes))).status_code, 401)
        response = await self.http.get('/chat', headers={'Cookie': 'token=local', 'X-Company-AI-Subject': 'sub-a'})
        self.assertEqual(response.status_code, 401)
        self.verified.assert_not_awaited()

    async def test_unlinked_pending_relinked_and_ambiguous_subjects_are_forbidden(self):
        self.assertEqual((await self.get(self.token(sub='unknown'))).status_code, 403)
        for changes in ({'role': 'pending'}, {'oauth': {'oidc': {'sub': 'sub-b'}}}):
            original = self.verified.return_value
            self.verified.return_value = {**original, **changes}
            self.assertEqual((await self.get(self.token())).status_code, 403)
            self.verified.return_value = original
        async with self.sessions.begin() as db:
            await db.execute(self.users.insert(), {'id': 'duplicate', 'oauth': {'oidc': {'sub': 'sub-a'}}})
        self.verified.reset_mock()
        self.assertEqual((await self.get(self.token())).status_code, 403)
        self.verified.assert_not_awaited()

    async def test_missing_configuration_and_unavailable_keys_are_service_errors(self):
        with patch.dict(os.environ, COMPANY_AGENT_VISIONNAIRE_AUDIENCE=''):
            self.assertEqual((await self.get(self.token())).status_code, 503)
        with patch.object(jwt.PyJWKClient, 'get_signing_key_from_jwt', side_effect=jwt.PyJWKClientConnectionError):
            self.assertEqual((await self.get(self.token())).status_code, 503)
        self.subject_claim.return_value = 'preferred_username'
        self.assertEqual((await self.get(self.token())).status_code, 503)
        self.discovery = None
        self.assertEqual((await self.get(self.token())).status_code, 503)
        self.verified.assert_not_awaited()


class VisionnaireModelGrantTests(unittest.IsolatedAsyncioTestCase):
    async def test_registered_model_and_pipe_are_required_even_for_host_bypass(self):
        alice = {'id': 'alice', 'role': 'user'}
        policy = SimpleNamespace(
            ENABLE_FUNCTIONS=True, BYPASS_MODEL_ACCESS_CONTROL=False,
            BYPASS_ADMIN_ACCESS_CONTROL=True, check_model_access=AsyncMock(),
        )
        self.enterContext(patch.object(visionnaire_identity, '_model_access', SimpleNamespace(load=lambda: policy)))
        functions = self.enterContext(patch.object(visionnaire_identity, '_functions'))
        models = self.enterContext(patch.object(visionnaire_identity, '_models'))
        pipe = SimpleNamespace(is_active=True, type='pipe')
        config = SimpleNamespace(is_active=True)
        functions.attribute.return_value.get_function_by_id = AsyncMock(return_value=pipe)
        models.attribute.return_value.get_model_by_id = AsyncMock(return_value=config)

        self.assertIs(await visionnaire_writer(alice), alice)
        checked = policy.check_model_access.await_args
        self.assertEqual(
            (checked.args[0].id, checked.args[1], checked.kwargs['model_info']), (
                'alice', {'id': 'company_work_assistant'}, config,
            ),
        )
        policy.check_model_access.side_effect = Exception('Model not found')
        with self.assertRaises(HTTPException) as denied:
            await visionnaire_writer(alice)
        self.assertEqual(denied.exception.status_code, 403)
        admin = {'id': 'admin', 'role': 'admin'}
        self.assertIs(await visionnaire_writer(admin), admin)
        policy.BYPASS_MODEL_ACCESS_CONTROL = True
        self.assertIs(await visionnaire_writer(alice), alice)
        for source, value in ((config, 'is_active'), (pipe, 'is_active'), (pipe, 'type'), (policy, 'ENABLE_FUNCTIONS')):
            with patch.object(source, value, False), self.assertRaises(HTTPException) as disabled:
                await visionnaire_writer(admin)
            self.assertEqual(disabled.exception.status_code, 503)
