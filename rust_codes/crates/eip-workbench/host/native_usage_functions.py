"""Bind stock WebUI Function instances to the same private socket as Company Agent."""

from functools import wraps
from importlib.resources import files
from types import MethodType

import aiohttp

from examples.identity.adapters.webui import verified_user
from native_agent_pipe import pipe_socket

IDENTITY = "A verified Keycloak OIDC subject is required for model access"
DAILY_IDENTITY = "無法確認你的 Keycloak 身分，因此無法安全讀取個人額度。請登出後以 Keycloak 重新登入。"
UNAVAILABLE = "目前無法讀取個人額度，請稍後再試；若持續發生請聯絡管理員。"


async def owner_id(user):
    if not isinstance(user, dict) or not isinstance(user.get("id"), str):
        return None
    try:
        current = await verified_user(user["id"])
    except Exception:
        return None
    if current.get("id") == user["id"] and current.get("role") in ("user", "admin"):
        return current["id"]
    return None


async def call(action, payload):
    try:
        connector = aiohttp.UnixConnector(path=str(pipe_socket()))
        async with aiohttp.ClientSession(
            connector=connector, timeout=aiohttp.ClientTimeout(total=165)
        ) as client:
            async with client.post(
                "http://localhost/functions/" + action, json=payload
            ) as response:
                value = await response.json()
                return response.status, value
    except (ValueError, KeyError, OSError, aiohttp.ClientError, TimeoutError):
        return 503, {}


async def inlet(self, body, __user__=None):
    owner = await owner_id(__user__)
    if owner is None:
        raise ValueError(IDENTITY)
    status, data = await call(
        "budget-subject",
        {
            "owner": owner,
            "provider": self.valves.oidc_provider,
            "supplied": body.get("user"),
        },
    )
    if status != 200 or not isinstance(data.get("user"), str):
        raise ValueError(
            data.get("detail")
            if status == 422 and isinstance(data.get("detail"), str)
            else IDENTITY
        )
    body["user"] = data["user"]
    return body


async def pipe(self, body, __user__=None, __request__=None):
    owner = await owner_id(__user__)
    if owner is None:
        return DAILY_IDENTITY
    if __request__ is None:
        return "個人額度查詢尚未完成伺服器端設定；請聯絡管理員。"
    status, data = await call("daily-usage", {"owner": owner})
    if status == 200 and isinstance(data.get("text"), str):
        return data["text"]
    return data["detail"] if isinstance(data.get("detail"), str) else UNAVAILABLE


def install():
    from open_webui import functions
    from open_webui.utils import filter as filters
    from open_webui.utils.plugin import get_function_contents_cache

    inventory = files("examples.openwebui.functions")
    owned = {
        "my_daily_usage": (
            inventory.joinpath("my_daily_usage_pipe.py").read_text().strip(),
            pipe,
        ),
        "keycloak_subject_budget": (
            inventory.joinpath("keycloak_subject_budget_filter.py").read_text().strip(),
            inlet,
        ),
    }

    def wrap(original):
        @wraps(original)
        async def load(request, function_id, *args, **kwargs):
            result = await original(request, function_id, *args, **kwargs)
            spec = owned.get(function_id)
            if spec:
                saved = get_function_contents_cache(request).get(function_id)
                instance = result[0]
                if isinstance(saved, str) and saved.strip() == spec[0]:
                    method = spec[1]
                    setattr(instance, method.__name__, MethodType(method, instance))
            return result

        load._native_usage_functions = True
        return load

    for module in (functions, filters):
        original = module.get_function_module_from_cache
        if not getattr(original, "_native_usage_functions", False):
            module.get_function_module_from_cache = wrap(original)
