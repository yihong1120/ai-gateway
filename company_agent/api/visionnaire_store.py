"""Visionnaire conversations share Open WebUI's owner, history and message locks."""
from __future__ import annotations

import time
from uuid import UUID
from uuid import uuid4
from uuid import uuid5

from fastapi import HTTPException
from sqlalchemy import select

from company_agent.api.visionnaire_files import MAX_FILE_BYTES
from examples.shared.runtime.modules import ModuleReference

_chats = ModuleReference('open_webui.models.chats')
_messages = ModuleReference('open_webui.models.chat_messages')
_files = ModuleReference('open_webui.models.files')
_db = ModuleReference('open_webui.internal.db')
_misc = ModuleReference('open_webui.utils.misc')
_MODEL = 'company_work_assistant'
_MARKER = 'visionnaire_company_agent'
_DEFAULT_TITLE = '新聊天室'


def _summary(chat):
    return {key: getattr(chat, key) for key in ('id', 'title', 'created_at', 'updated_at')}


def _owned_rooms(chat, owner):
    return (
        chat.user_id == owner, chat.meta[_MARKER].as_boolean().is_(True), chat.archived.is_(False),
    )


def _check_room(room, owner):
    if (
        room is None or room.user_id != owner or room.archived
        or (room.meta or {}).get(_MARKER) is not True
    ):
        raise HTTPException(404, '找不到聊天室。')


async def list_chats(owner, offset=0, limit=50):
    chat = _chats.attribute('Chat')
    query = (
        select(chat.id, chat.title, chat.created_at, chat.updated_at).where(*_owned_rooms(chat, owner))
        .order_by(chat.updated_at.desc(), chat.id).offset(offset).limit(limit)
    )
    async with _db.attribute('get_async_db')() as db:
        return [_summary(row) for row in (await db.execute(query)).all()]


async def require_chat(owner, chat_id):
    chat = _chats.attribute('Chat')
    query = select(chat.id, chat.title, chat.created_at, chat.updated_at).where(
        chat.id == chat_id, *_owned_rooms(chat, owner),
    )
    async with _db.attribute('get_async_db')() as db:
        row = (await db.execute(query)).one_or_none()
    if row is None:
        raise HTTPException(404, '找不到聊天室。')
    return _summary(row)


async def create_chat(owner, title=None):
    chats, form = _chats.attributes('Chats', 'ChatForm')
    room = await chats.insert_new_chat(
        str(uuid4()), owner, form(chat={'title': title or _DEFAULT_TITLE, 'models': [_MODEL]}),
        internal_meta={_MARKER: True},
    )
    return _summary(room)


def _attachment_ids(message):
    return [item['id'] for item in message.get('files') or [] if isinstance(item, dict) and item.get('id')]


def _public_message(message):
    job = message.get('company_agent_job_id')
    return {
        'id': message['id'], 'parent_id': message.get('parentId'), 'role': message['role'],
        'content': message.get('visionnaire_content', message.get('content', '')),
        'done': message.get('done', message['role'] == 'user'),
        'created_at': message.get('timestamp'), 'attachment_ids': _attachment_ids(message),
        'request_id': message.get('visionnaire_request_id'), 'job_id': job,
        'error': None if job else message.get('visionnaire_dispatch_error'),
    }


async def get_chat(owner, chat_id):
    chat = _chats.attribute('Chat')
    async with _db.attribute('get_async_db')() as db:
        room = (
            await db.execute(
                select(chat.id, chat.title, chat.created_at, chat.updated_at, chat.current_message_id)
                .where(chat.id == chat_id, *_owned_rooms(chat, owner)),
            )
        ).one_or_none()
        if room is None:
            raise HTTPException(404, '找不到聊天室。')
        messages = await _messages.attribute('ChatMessages').get_messages_map_by_chat_id(chat_id, db=db)
    branch = _misc.attribute('get_message_list')(messages or {}, room.current_message_id)
    turns = [_public_message(m) for m in branch if m.get('role') in {'user', 'assistant'}]
    return {**_summary(room), 'messages': turns}


async def _owned_files(db, owner, chat_id, file_ids):
    if not file_ids:
        return []
    file = _files.attribute('File')
    rows = await db.execute(
        select(file.id, file.filename, file.meta).where(
            file.user_id == owner, file.id.in_(file_ids), file.path.is_not(None), file.path != '',
            file.meta['data']['visionnaire_chat_id'].as_string() == chat_id,
        ),
    )
    names = {}
    total = 0
    for row in rows:
        size = row.meta.get('size')
        if type(size) is not int or not 0 < size <= MAX_FILE_BYTES:
            raise HTTPException(413, '附件不可為空，且單檔須在 20 MB 以內。')
        names[row.id] = row.meta.get('name') or row.filename
        total += size
    if any(key not in names for key in file_ids):
        raise HTTPException(404, '附件不存在或不屬於此聊天室。')
    if total > 50_000_000:
        raise HTTPException(413, '本次訊息的附件合計超過 50 MB。')
    return [{'type': 'file', 'id': key, 'name': names[key]} for key in file_ids]


async def prepare_turn(owner, chat_id, request_id, content, attachment_ids):
    """Persist both messages in one native chat transaction before enqueueing a job."""
    chats = _chats.attribute('Chats')
    messages = _messages.attribute('ChatMessages')
    request_id = str(request_id)
    attachment_ids = [str(key) for key in attachment_ids]
    room_uuid = UUID(chat_id)
    user_id = str(uuid5(room_uuid, 'user/' + request_id))
    assistant_id = str(uuid5(room_uuid, 'assistant/' + request_id))
    async with chats._chat_transaction(chat_id) as (db, room):
        _check_room(room, owner)
        parent = room.current_message_id
        ids = [user_id, assistant_id] + ([parent] if parent else [])
        saved = await messages.get_messages_map_by_message_ids(chat_id, ids, db=db)
        if user_id in saved or assistant_id in saved:
            user, reply = saved.get(user_id, {}), saved.get(assistant_id, {})
            if (
                user.get('role') != 'user' or reply.get('role') != 'assistant'
                or reply.get('parentId') != user_id or user.get('visionnaire_request_id') != request_id
                or reply.get('visionnaire_request_id') != request_id or user.get('content') != content
                or _attachment_ids(user) != attachment_ids
            ):
                raise HTTPException(409, '此請求識別碼已用於其他訊息內容。')
            if reply.get('visionnaire_dispatch_error') and not reply.get('company_agent_job_id'):
                if parent != assistant_id:
                    raise HTTPException(409, '這則送件失敗後已有新訊息，請另送新訊息。')
                reply.update(done=False, visionnaire_dispatch_error=None)
                await messages.upsert_message(assistant_id, chat_id, owner, reply, db=db)
            return user_id, assistant_id

        if parent and (
            parent not in saved or saved[parent].get('role') != 'assistant' or saved[parent].get('done') is False
        ):
            raise HTTPException(409, '上一則回覆尚未完成，請稍後再傳送。')
        history = {'messages': saved, 'currentId': parent}
        common = {'user_id': owner, 'timestamp': int(time.time()), 'visionnaire_request_id': request_id}
        user = chats.upsert_message_to_history(
            history, user_id, {
                **common, 'role': 'user', 'content': content, 'parentId': parent, 'models': [_MODEL],
                'files': await _owned_files(db, owner, chat_id, attachment_ids),
            },
        )
        reply = chats.upsert_message_to_history(
            history, assistant_id, {
                **common, 'role': 'assistant', 'content': '', 'parentId': user_id, 'model': _MODEL, 'done': False,
            },
        )
        if parent:
            await messages.upsert_message(parent, chat_id, saved[parent].get('user_id') or owner, saved[parent], db=db)
        await messages.upsert_message(user_id, chat_id, owner, user, db=db)
        await messages.upsert_message(assistant_id, chat_id, owner, reply, db=db)
        room.current_message_id = assistant_id
        room.updated_at = common['timestamp']
        if not parent and room.title == _DEFAULT_TITLE:
            room.title = content.strip().splitlines()[0][:64]
            room.chat = {**(room.chat or {}), 'title': room.title}
    return user_id, assistant_id


async def reject_turn(owner, chat_id, assistant_message_id, detail):
    """Release a rejected submission without overwriting a worker's delivered message."""
    chats, messages = _chats.attribute('Chats'), _messages.attribute('ChatMessages')
    async with chats._chat_transaction(chat_id) as (db, room):
        _check_room(room, owner)
        saved = await messages.get_messages_map_by_message_ids(chat_id, [assistant_message_id], db=db)
        reply = saved.get(assistant_message_id, {})
        if (
            room.current_message_id == assistant_message_id and reply.get('role') == 'assistant'
            and reply.get('visionnaire_request_id') and not reply.get('company_agent_job_id')
            and not reply.get('content')
        ):
            reply.update(done=True, visionnaire_dispatch_error=detail)
            await messages.upsert_message(assistant_message_id, chat_id, owner, reply, db=db)
