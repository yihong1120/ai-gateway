"""Exercise the host's chat transactions in an isolated, temporary WebUI database."""
from __future__ import annotations

import asyncio
import os
import subprocess
import sys
import tempfile
import unittest
from importlib.util import find_spec
from pathlib import Path
from unittest.mock import AsyncMock
from unittest.mock import patch
from uuid import uuid4

from fastapi import HTTPException
from sqlalchemy import delete

from company_agent.api import visionnaire_store as store


class VisionnaireStoreTests(unittest.TestCase):
    @unittest.skipUnless(find_spec('open_webui'), 'Requires the Open WebUI host package')
    def test_webui_owned_chat_storage(self):
        # WebUI binds its engine on import. A child process guarantees isolation from
        # application configuration and from other tests that mock host modules.
        with tempfile.TemporaryDirectory() as directory:
            result = subprocess.run(
                [sys.executable, '-m', 'company_agent.tests.test_visionnaire_store'], capture_output=True,
                text=True, timeout=90, cwd=Path(__file__).resolve().parents[2],
                env={
                    'PATH': os.environ['PATH'], 'DATA_DIR': directory,
                    'DATABASE_URL': f'sqlite:///{directory}/webui.db', 'WEBUI_AUTH': 'False',
                    'ENABLE_DB_MIGRATIONS': 'False', 'OFFLINE_MODE': 'True',
                },
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    async def exercise_storage(self):
        chats, chat, form = store._chats.attributes('Chats', 'Chat', 'ChatForm')
        message = store._messages.attribute('ChatMessage')
        file = store._files.attribute('File')
        engine = store._db.attribute('async_engine')
        async with engine.begin() as connection:
            for table in (chat, message, file):
                await connection.run_sync(table.__table__.create)
        with patch.object(chats, 'require_chat_creation_permission', new_callable=AsyncMock):
            alice = await store.create_chat('alice')
            await store.create_chat('bob', 'Bob only')
            ordinary = await chats.insert_new_chat(str(uuid4()), 'alice', form(chat={'title': 'WebUI only'}))
        room = alice['id']
        self.assertEqual(await store.list_chats('alice'), [alice])
        self.assertEqual((await store.get_chat('alice', room))['messages'], [])
        for owner, chat_id in [('bob', room), ('alice', ordinary.id)]:
            for op in (store.get_chat, store.require_chat):
                with self.assertRaises(HTTPException) as failure:
                    await op(owner, chat_id)
                self.assertEqual(failure.exception.status_code, 404)
            with self.assertRaises(HTTPException) as failure:
                await store.prepare_turn(owner, chat_id, uuid4(), '私有訊息', [])
            self.assertEqual(failure.exception.status_code, 404)

        def upload(owner='alice', chat_id=room, size=15_000_000, path='sample.pdf'):
            return file(
                id=str(uuid4()), user_id=owner, filename='表單.pdf', path=path,
                meta={'size': size, 'data': {'visionnaire_chat_id': chat_id}},
            )
        valid = [upload() for _ in range(4)]
        owned = valid[0].id
        foreign, other_chat, no_path = upload(owner='bob'), upload(chat_id=ordinary.id), upload(path=None)
        large, empty = upload(size=20_000_001), upload(size=0)
        async with store._db.attribute('get_async_db')() as db:
            db.add_all([*valid, foreign, other_chat, no_path, large, empty])
            await db.commit()
        key = str(uuid4())
        invalid = [(404, [row.id]) for row in (foreign, other_chat, no_path)]
        invalid += [(413, [large.id]), (413, [empty.id]), (413, [row.id for row in valid])]
        for expected, ids in invalid:
            with self.assertRaises(HTTPException) as failure:
                await store.prepare_turn('alice', room, key, '分析附件', ids)
            self.assertEqual(failure.exception.status_code, expected)
        self.assertEqual((await store.get_chat('alice', room))['messages'], [])

        async def send():
            return await store.prepare_turn('alice', room, key, '分析附件', [owned])

        first, duplicate = await asyncio.gather(send(), send())
        self.assertEqual(first, duplicate)
        for content, files in [('另一個指令', [owned]), ('分析附件', [])]:
            with self.assertRaises(HTTPException) as failure:
                await store.prepare_turn('alice', room, key, content, files)
            self.assertEqual(failure.exception.status_code, 409)
        details = await store.get_chat('alice', room)
        user, reply = details['messages']
        self.assertEqual(details['title'], '分析附件')
        self.assertEqual((user['id'], reply['id']), first)
        self.assertEqual((reply['request_id'], reply['parent_id'], user['attachment_ids']), (key, first[0], [owned]))
        self.assertFalse(reply['done'])
        with self.assertRaises(HTTPException) as failure:
            await store.prepare_turn('alice', room, uuid4(), '等一下', [])
        self.assertEqual(failure.exception.status_code, 409)

        await store.reject_turn('alice', room, first[1], '佇列已滿')
        self.assertEqual((await store.get_chat('alice', room))['messages'][-1]['error'], '佇列已滿')
        self.assertEqual(await send(), first)
        self.assertIsNone((await store.get_chat('alice', room))['messages'][-1]['error'])
        await chats.upsert_message_to_chat_by_id_and_message_id(
            room, first[1], {
                'content': 'WebUI 回覆', 'visionnaire_content': '回覆', 'done': True, 'company_agent_job_id': 'job',
            },
        )
        await store.reject_turn('alice', room, first[1], '已完成的送件')
        second = await store.prepare_turn('alice', room, uuid4(), '接續', [])
        history = (await store.get_chat('alice', room))['messages']
        self.assertEqual([m['id'] for m in history], [*first, *second])
        self.assertEqual((history[1]['content'], history[1]['job_id'], history[1]['error']), ('回覆', 'job', None))
        async with store._db.attribute('get_async_db')() as db:
            await db.execute(delete(file).where(file.id == owned))
            await db.commit()
        self.assertEqual(await send(), first)
        await store.reject_turn('alice', room, second[1], '佇列已滿')
        await store.prepare_turn('alice', room, uuid4(), '新指令', [])
        with self.assertRaises(HTTPException) as failure:
            await store.prepare_turn('alice', room, history[3]['request_id'], '接續', [])
        self.assertEqual(failure.exception.status_code, 409)
        await engine.dispose()


if __name__ == '__main__':
    asyncio.run(VisionnaireStoreTests().exercise_storage())
