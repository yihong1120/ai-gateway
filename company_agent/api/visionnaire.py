"""Visionnaire chat API. The BFF passes the employee's verified access token."""
from __future__ import annotations

from urllib.parse import quote
from uuid import UUID

from fastapi import APIRouter
from fastapi import Depends
from fastapi import HTTPException
from fastapi import Query
from fastapi import Request
from fastapi.responses import Response
from pydantic import BaseModel
from pydantic import ConfigDict
from pydantic import Field
from pydantic import field_validator

from company_agent.api import visionnaire_store as rooms
from company_agent.api.pipe import submit_saved_turn
from company_agent.api.service import service
from company_agent.api.visionnaire_files import save_attachment
from company_agent.api.visionnaire_identity import visionnaire_user
from company_agent.api.visionnaire_identity import visionnaire_writer
from examples.identity.providers.subjects import linked_subject
from examples.shared.runtime.browser import PrivateRoute

router = APIRouter(prefix='/api/visionnaire/chat/v1', route_class=PrivateRoute)


class NewChat(BaseModel):
    model_config = ConfigDict(extra='forbid')
    title: str = Field(default='新聊天室', min_length=1, max_length=120, pattern=r'^[^\x00]+$')


class NewMessage(BaseModel):
    model_config = ConfigDict(extra='forbid')
    request_id: UUID
    content: str = Field(min_length=1, max_length=10000, pattern=r'^[^\x00]+$')
    attachment_ids: list[UUID] = Field(default_factory=list, max_length=20)

    @field_validator('content')
    @classmethod
    def nonblank(cls, value):
        if not value.strip():
            raise ValueError('請輸入訊息。')
        return value

    @field_validator('attachment_ids')
    @classmethod
    def unique_files(cls, value):
        if len(set(value)) != len(value):
            raise ValueError('附件不可重複。')
        return value


def turn_jobs(store, owner, subject, chat_id, message_ids):
    """Look up receipts even if the outbox has not delivered its first status yet."""
    with store.db() as db:
        rows = db.execute(
            "SELECT id,request_id,request_aliases FROM web_jobs WHERE kind='company' "
            'AND owner=%s AND subject=%s AND chat=%s AND (request_id=ANY(%s) OR request_aliases && %s::text[])',
            (owner, subject, chat_id, message_ids, message_ids),
        ).fetchall()
    return {message: job for job, primary, aliases in rows for message in [primary, *aliases]}


def job_chat(store, owner, subject, key, *, artifact=False):
    # Outputs belong to engine jobs; clients address durable web jobs. Verify both
    # the engine owner and the submitting principal before resolving the room.
    with store.db() as db:
        if artifact:
            row = db.execute(
                'SELECT w.chat FROM artifacts a JOIN web_jobs w ON w.engine_job=a.job AND w.owner=a.owner '
                "WHERE a.id=%s AND w.owner=%s AND w.subject=%s AND w.kind='company'",
                (key, owner, subject),
            ).fetchone()
        else:
            row = db.execute(
                "SELECT chat FROM web_jobs WHERE id=%s AND owner=%s AND subject=%s AND kind='company'",
                (key, owner, subject),
            ).fetchone()
    if not row:
        raise HTTPException(404, '找不到這筆聊天工作或成果。')
    return row[0]


async def require_job(svc, user, key, *, artifact=False):
    owner = user['id']
    chat_id = await svc._io(job_chat, svc.queue.store, owner, linked_subject(user['oauth']), key, artifact=artifact)
    await rooms.require_chat(owner, chat_id)


async def job_result(svc, owner, key):
    job = await svc._io(svc.result, owner, key)
    result = {k: job[k] for k in ('id', 'status', 'progress', 'answer', 'error', 'notices') if k in job}
    result['files'] = [
        {'id': f['id'], 'name': f['name'], 'url': '/bff/chat/v1/artifacts/' + f['id']}
        for f in job['files']
    ]
    return result


@router.get('/chats')
async def list_chats(offset: int = Query(0, ge=0), limit: int = Query(50, ge=1, le=100), user=Depends(visionnaire_user)):
    return {'chats': await rooms.list_chats(user['id'], offset=offset, limit=limit)}


@router.post('/chats', status_code=201)
async def create_chat(body: NewChat, user=Depends(visionnaire_writer)):
    return await rooms.create_chat(user['id'], body.title.strip() or '新聊天室')


@router.get('/chats/{chat_id}')
async def chat_detail(chat_id: UUID, user=Depends(visionnaire_user)):
    owner, room = user['id'], str(chat_id)
    detail = await rooms.get_chat(owner, room)
    assistants = [m for m in detail['messages'] if m['role'] == 'assistant']
    if assistants:
        svc = service()
        jobs = await svc._io(
            turn_jobs, svc.queue.store, owner, linked_subject(user['oauth']), room, [m['id'] for m in assistants],
        )
        for msg in assistants:
            msg['job_id'] = jobs.get(msg['id'])
    return detail


@router.post('/chats/{chat_id}/attachments', status_code=201)
async def upload(chat_id: UUID, request: Request, user=Depends(visionnaire_writer)):
    room = str(chat_id)
    await rooms.require_chat(user['id'], room)
    return await save_attachment(request, user, room)


@router.post('/chats/{chat_id}/messages', status_code=202)
async def send_message(chat_id: UUID, body: NewMessage, user=Depends(visionnaire_writer)):
    owner, room = user['id'], str(chat_id)
    ids = [str(key) for key in body.attachment_ids]
    svc = service()
    user_msg, assistant = await rooms.prepare_turn(owner, room, str(body.request_id), body.content, ids)
    jobs = await svc._io(turn_jobs, svc.queue.store, owner, linked_subject(user['oauth']), room, [assistant])
    key = jobs.get(assistant)
    if key is None:
        try:
            key = await submit_saved_turn(svc, user, room, assistant, user_msg)
        except (HTTPException, ValueError) as failure:
            # These are definite input rejections. An uncertain DB/transport failure
            # leaves the same request recoverable, even after a process restart.
            if isinstance(failure, HTTPException) and failure.status_code >= 500:
                raise
            detail = failure.detail if isinstance(failure, HTTPException) else str(failure)
            await rooms.reject_turn(owner, room, assistant, detail)
            if isinstance(failure, HTTPException):
                raise
            raise HTTPException(409, detail) from failure
    return {'chat_id': room, 'user_message_id': user_msg, 'assistant_message_id': assistant, 'job_id': key}


@router.get('/jobs/{job_id}')
async def get_job(job_id: UUID, user=Depends(visionnaire_user)):
    svc, key = service(), str(job_id)
    await require_job(svc, user, key)
    return await job_result(svc, user['id'], key)


@router.post('/jobs/{job_id}/cancel')
async def cancel_job(job_id: UUID, user=Depends(visionnaire_user)):
    svc, key = service(), str(job_id)
    await require_job(svc, user, key)
    await svc.cancel(user['id'], key, wait=False)
    return await job_result(svc, user['id'], key)


@router.get('/artifacts/{artifact_id}')
async def download(artifact_id: UUID, user=Depends(visionnaire_user)):
    svc, key = service(), str(artifact_id)
    await require_job(svc, user, key, artifact=True)
    name, sha, payload = await svc._io(svc.queue.store.read_artifact, user['id'], key)
    return Response(
        payload, media_type='application/octet-stream', headers={
            'Content-Disposition': "attachment; filename*=UTF-8''" + quote(name, safe=''), 'ETag': '"' + sha + '"',
        },
    )
