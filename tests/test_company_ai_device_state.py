"""Exact expiry boundaries and credential separation for device requests."""
from __future__ import annotations

import unittest

from examples.company_ai_access.protocols.messages import envelope
from examples.company_ai_access.services.device_state import expiration_reason
from examples.company_ai_access.services.device_state import key_error


class DeviceStateTests(unittest.TestCase):
    def device(self, **updates):
        return dict(
            status='active', expires_at=200, hard_expires_at=300,
            acked=False, delivery_until=150, **updates,
        )

    def test_delivery_expires_at_deadline_but_acknowledged_device_survives(self):
        device = self.device()
        enrollment = {'expires_at': 100, 'activation_until': 160, 'delivery_until': 150}
        self.assertIsNone(key_error(device, 149))
        self.assertIsNone(expiration_reason(device, enrollment, 149))
        self.assertEqual(key_error(device, 150), 'ai_access_activation_required')
        self.assertEqual(expiration_reason(device, enrollment, 150), 'lease_or_delivery_expired')
        device['acked'] = True
        self.assertIsNone(key_error(device, 150))
        self.assertIsNone(expiration_reason(device, None, 150))

    def test_expired_or_revoked_credentials_never_pass_delivery_grace(self):
        device = self.device()
        self.assertEqual(key_error(device, 200), 'ai_access_confirmation_required')
        self.assertEqual(expiration_reason(device, None, 300), 'confirmation_expired')
        device['status'] = 'revoked'
        self.assertEqual(key_error(device, 149), 'ai_access_invalid_key')
        self.assertIsNone(expiration_reason(device, None, 300))
        self.assertEqual(key_error(None, 149), 'ai_access_invalid_key')

    def test_anthropic_routing_overrides_are_removed_without_mutating_input(self):
        value = {
            'model': 'allowed', 'messages': [{'role': 'user', 'content': 'hello'}],
            'api_base': 'https://other.invalid', 'api_key': 'untrusted',
            'metadata': {'user_id': 'other'}, 'user': 'other', 'stream': True,
        }
        body = envelope(value)
        self.assertEqual(set(body), {'model', 'messages', 'stream'})
        self.assertIn('api_key', value)

    def test_azure_cli_effort_filter_preserves_output_format_and_native_claude_thinking(self):
        request = {
            'model': 'Kimi-K2.5', 'thinking': {'type': 'adaptive'},
            'output_config': {'effort': 'high', 'format': {'type': 'json_schema'}},
        }
        filtered = envelope(request)
        self.assertNotIn('thinking', filtered)
        self.assertEqual(filtered['output_config'], {'format': {'type': 'json_schema'}})
        self.assertEqual(request['output_config']['effort'], 'high')
        self.assertNotIn('output_config', envelope({**request, 'output_config': {'effort': 'high'}}))
        claude = {**request, 'model': 'claude-opus-5'}
        self.assertEqual(envelope(claude), claude)

    def test_flash_lite_omits_explicit_cache_hints_without_modifying_tool_arguments(self):
        mark = {'cache_control': {'type': 'ephemeral'}}
        args = {'cache_control': 'application data'}
        tool = {'name': 'lookup', 'input_schema': {'type': 'object', 'properties': args}, **mark}
        call = {'type': 'tool_use', 'input': args, **mark}
        req = {
            'model': 'gemini-3.5-flash-lite', 'system': [{'type': 'text', 'text': 'short', **mark}],
            'tools': [tool], 'messages': [{'role': 'user', 'content': 'hello'}, {'role': 'assistant', 'content': [call]}],
        }
        body = envelope(req)
        self.assertEqual(body['system'], [{'type': 'text', 'text': 'short'}])
        self.assertEqual(body['tools'], [{'name': 'lookup', 'input_schema': tool['input_schema']}])
        self.assertEqual(body['messages'][0]['content'], 'hello')
        self.assertEqual(body['messages'][1]['content'], [{'type': 'tool_use', 'input': args}])
        self.assertIn('cache_control', req['messages'][1]['content'][0])
