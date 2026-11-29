"""OpenAI Chat Completions for the Antigravity enterprise gateway."""
from __future__ import annotations

from examples.company_ai_access.errors import error

ANTIGRAVITY_BASE_PATH = '/company-ai/v1/antigravity'
CHAT_COMPLETION_PATHS = {'/company-ai/v1/chat/completions', ANTIGRAVITY_BASE_PATH + '/v1/chat/completions'}


def _message(value):
    if not isinstance(value, dict) or value.get('role') not in ('system', 'developer', 'user', 'assistant', 'tool'):
        raise error(400, 'ai_access_invalid_input')
    fields = ('role', 'name', 'content', 'tool_call_id', 'tool_calls', 'reasoning_content', 'refusal')
    msg = {k: value[k] for k in fields if k in value}
    # LiteLLM also returns text-part signatures on the assistant message.
    metadata = value.get('provider_specific_fields')
    if msg['role'] == 'assistant' and isinstance(metadata, dict) and 'thought_signatures' in metadata:
        signatures = metadata['thought_signatures']
        if not isinstance(signatures, list) or not all(isinstance(signature, str) for signature in signatures):
            raise error(400, 'ai_access_invalid_input')
        msg['provider_specific_fields'] = {'thought_signatures': signatures}
    content = msg.get('content')
    if isinstance(content, list):
        parts = []
        for part in content:
            if isinstance(part, dict) and part.get('type') == 'text' and isinstance(part.get('text'), str):
                parts.append({'type': 'text', 'text': part['text']})
            elif isinstance(part, dict) and part.get('type') == 'image_url':
                image = part.get('image_url')
                if (
                    not isinstance(image, dict)
                    or not isinstance(image.get('url'), str)
                    or not image['url'].startswith(
                        ('data:image/png;base64,', 'data:image/jpeg;base64,', 'data:image/webp;base64,'),
                    )
                ):
                    raise error(400, 'ai_access_remote_content_not_allowed')
                parts.append({'type': 'image_url', 'image_url': {k: image[k] for k in ('url', 'detail') if k in image}})
            else:
                raise error(400, 'ai_access_invalid_input')
        msg['content'] = parts
    elif not isinstance(content, str) and not (
        content is None and msg['role'] == 'assistant' and msg.get('tool_calls')
    ):
        raise error(400, 'ai_access_invalid_input')
    if 'tool_calls' in msg:
        if msg['role'] != 'assistant' or not isinstance(msg['tool_calls'], list):
            raise error(400, 'ai_access_invalid_tools')
        # Preserve provider thought signatures alongside each call ID so Gemini
        # can accept the subsequent tool result.
        for call in msg['tool_calls']:
            if (
                not isinstance(call, dict)
                or call.get('type') != 'function'
                or not isinstance(call.get('function'), dict)
            ):
                raise error(400, 'ai_access_invalid_tools')
    return msg


def envelope(value):
    messages = value.get('messages')
    if not isinstance(messages, list) or not messages:
        raise error(400, 'ai_access_invalid_input')
    if value.get('store') not in (None, False):
        raise error(400, 'ai_access_stateless_responses_required')
    tools = value.get('tools', [])
    if not isinstance(tools, list):
        raise error(400, 'ai_access_invalid_tools')
    choice = value.get('tool_choice')
    if isinstance(choice, dict):
        tools = [*tools, choice]
    elif choice not in (None, 'auto', 'none', 'required'):
        raise error(400, 'ai_access_invalid_tools')
    for tool in tools:
        if not isinstance(tool, dict) or tool.get('type') != 'function' or not isinstance(tool.get('function'), dict):
            raise error(400, 'ai_access_hosted_tools_not_allowed')
    fields = (
        'model',
        'tools',
        'tool_choice',
        'parallel_tool_calls',
        'stream',
        'stream_options',
        'response_format',
        'max_tokens',
        'max_completion_tokens',
        'temperature',
        'top_p',
        'stop',
        'reasoning_effort',
        'frequency_penalty',
        'presence_penalty',
        'seed',
    )
    # Never forward client-selected upstreams, credentials or billing metadata.
    return {**{k: value[k] for k in fields if k in value}, 'messages': [_message(m) for m in messages]}


def attribution_headers(headers):
    selected = {}
    for name in ('user-agent', 'x-goog-api-client'):
        value = headers.get(name, '')
        if value and len(value) <= 1024 and value.isascii() and value.isprintable():
            selected[name] = value
    return selected
