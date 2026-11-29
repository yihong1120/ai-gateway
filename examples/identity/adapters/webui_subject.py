"""Resolve a verified OIDC subject to exactly one active WebUI account."""
from __future__ import annotations

from fastapi import HTTPException
from sqlalchemy import select

from examples.identity.adapters.webui import verified_user
from examples.identity.providers.subjects import linked_subject
from examples.shared.runtime.modules import ModuleReference

_webui_db = ModuleReference('open_webui.internal.db')
_webui_users = ModuleReference('open_webui.models.users')


async def active_user_for_subject(subject):
    get_async_db_context = _webui_db.attribute('get_async_db_context')
    User = _webui_users.attribute('User')
    async with get_async_db_context() as db:
        owners = (
            await db.execute(
                select(User.id).where(User.oauth['oidc']['sub'].as_string() == subject).limit(2),
            )
        ).scalars().all()
    if len(owners) != 1:
        return None

    owner = owners[0]
    try:
        user = await verified_user(owner)
    except ValueError:
        return None
    except HTTPException as failure:
        if failure.status_code in {401, 403}:
            return None
        raise
    if (
        user.get('id') == owner and user.get('role') in {'user', 'admin'}
        and linked_subject(user.get('oauth')) == subject
    ):
        return user
    return None
