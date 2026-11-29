"""Anthropic request fields permitted by the company device credential."""
from __future__ import annotations

FIELDS = frozenset({
    'model', 'messages', 'max_tokens', 'system', 'tools', 'tool_choice',
    'temperature', 'top_p', 'top_k', 'stop_sequences', 'stream', 'thinking',
    'output_config', 'context_management', 'service_tier',
})

_AZURE_MODELS_WITHOUT_EFFORT = {'Kimi-K2.5', 'Kimi-K2.6', 'DeepSeek-V4-Flash', 'DeepSeek-V4-Pro', 'grok-4.6'}


def _without_cache_breakpoints(blocks):
    if not isinstance(blocks, list):
        return blocks
    return [
        {k: v for k, v in block.items() if k != 'cache_control'} if isinstance(block, dict) else block
        for block in blocks
    ]


def envelope(value):
    # Exclude provider URLs, credentials and routing overrides before transport.
    body = {key: item for key, item in value.items() if key in FIELDS}
    model = body.get('model')
    if model in _AZURE_MODELS_WITHOUT_EFFORT:
        # Claude Code attaches adaptive thinking to non-Claude aliases, too.
        # The Azure chat adapter for these five deployments rejects reasoning_effort.
        body.pop('thinking', None)
        if isinstance(body.get('output_config'), dict):
            output = {k: v for k, v in body.pop('output_config').items() if k != 'effort'}
            if output:
                body['output_config'] = output
    elif model == 'gemini-3.5-flash-lite':
        # Explicit Vertex caches require 4096 tokens even for the first short CLI turn.
        # Let Vertex manage caching and preserve the messages, tools and their JSON data.
        for key in ('system', 'tools'):
            if key in body:
                body[key] = _without_cache_breakpoints(body[key])
        if isinstance(body.get('messages'), list):
            body['messages'] = [
                {**msg, 'content': _without_cache_breakpoints(msg['content'])}
                if isinstance(msg, dict) and 'content' in msg else msg for msg in body['messages']
            ]
    return body
