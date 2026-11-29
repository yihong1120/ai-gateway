"""Authenticate Visionnaire access tokens and resolve the corresponding WebUI owner."""
from __future__ import annotations

import os
from functools import lru_cache
from types import SimpleNamespace
from urllib.parse import urlsplit

import jwt
from fastapi import Depends
from fastapi import HTTPException
from fastapi import Request

from examples.identity.adapters.webui_subject import active_user_for_subject
from examples.identity.providers.oidc import OidcTokenVerifier
from examples.shared.runtime.modules import ModuleReference

_DISCOVERY_SUFFIX = '/.well-known/openid-configuration'
COMPANY_MODEL = 'company_work_assistant'
_config = ModuleReference('open_webui.models.config')
_functions = ModuleReference('open_webui.models.functions')
_models = ModuleReference('open_webui.models.models')
_model_access = ModuleReference('open_webui.utils.models')


@lru_cache(maxsize=4)
def _verifier(discovery_url: str, audience: str) -> OidcTokenVerifier:
    url = urlsplit(discovery_url)
    if (
        not audience or url.scheme != 'https' or not url.hostname or url.username is not None
        or url.password is not None or url.query or url.fragment or not url.path.endswith(_DISCOVERY_SUFFIX)
    ):
        raise HTTPException(503, '尚未設定 Visionnaire 聊天的 Keycloak 身分驗證。')
    issuer = discovery_url.removesuffix(_DISCOVERY_SUFFIX)
    return OidcTokenVerifier(
        issuer=issuer, audiences=(audience,), algorithms=('RS256',),
        jwks_url=issuer + '/protocol/openid-connect/certs',
    )


async def visionnaire_user(request: Request) -> dict:
    unauthorized = HTTPException(
        401, '請使用有效的 Visionnaire 登入身分。',
        headers={'WWW-Authenticate': 'Bearer', 'Cache-Control': 'no-store'},
    )
    credentials = request.headers.getlist('authorization')
    if len(credentials) != 1:
        raise unauthorized
    scheme, _, token = credentials[0].partition(' ')
    if scheme.lower() != 'bearer' or not token or len(token) > 16384 or any(c.isspace() for c in token):
        raise unauthorized

    manager = getattr(request.app.state, 'oauth_manager', None)
    discovery = manager.get_server_metadata_url('oidc') if manager else None
    # The active WebUI provider owns oauth.oidc.sub, including when the host
    # has a persisted provider configuration that overrides its environment.
    verifier = _verifier(discovery or '', os.getenv('COMPANY_AGENT_VISIONNAIRE_AUDIENCE', '').strip())
    try:
        claims = await verifier.decode_access_token(token)
    except jwt.InvalidTokenError as failure:
        if isinstance(failure.__cause__, jwt.PyJWKClientConnectionError):
            raise HTTPException(503, '暫時無法驗證 Visionnaire 身分。') from None
        raise unauthorized from None
    subject = claims['sub']
    if claims.get('typ') != 'Bearer' or subject != subject.strip() or len(subject) > 255:
        raise unauthorized
    # The WebUI callback can be configured to persist a different identity
    # claim in oauth.oidc.sub. Only its native OIDC subject can bind this API.
    if await _config.attribute('Config').get('oauth.sub_claim') not in (None, '', 'sub'):
        raise HTTPException(503, '公司工作助理的 OIDC 帳號連結須採用 sub。')
    user = await active_user_for_subject(subject)
    if user is None:
        raise HTTPException(403, '請先使用相同的 Keycloak 帳號登入公司工作助理並確認帳號已啟用。')
    return user


async def visionnaire_writer(user=Depends(visionnaire_user)) -> dict:
    """Apply the host's current model availability and grants before accepting work."""
    model_access = _model_access.load()
    if not model_access.ENABLE_FUNCTIONS:
        raise HTTPException(503, '公司工作助理尚未啟用。')
    function = await _functions.attribute('Functions').get_function_by_id(COMPANY_MODEL)
    model = await _models.attribute('Models').get_model_by_id(COMPANY_MODEL)
    if not function or function.type != 'pipe' or not function.is_active or not model or not model.is_active:
        raise HTTPException(503, '公司工作助理尚未啟用。')
    bypass_admin = user['role'] == 'admin' and model_access.BYPASS_ADMIN_ACCESS_CONTROL
    if model_access.BYPASS_MODEL_ACCESS_CONTROL or bypass_admin:
        return user
    try:
        await model_access.check_model_access(SimpleNamespace(**user), {'id': COMPANY_MODEL}, model_info=model)
    except Exception as failure:
        # WebUI 0.13's helper uses an untyped "Model not found" for ACL denials.
        if type(failure) is Exception and str(failure) == 'Model not found':
            raise HTTPException(403, '此帳號沒有公司工作助理的使用權限。') from None
        raise HTTPException(503, '暫時無法驗證公司工作助理的使用權限。') from failure
    return user
