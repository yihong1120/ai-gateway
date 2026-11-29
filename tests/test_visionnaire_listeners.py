"""Check actual socket routing and the single shared application lifespan."""
from __future__ import annotations

import socket
import unittest
from concurrent.futures import ThreadPoolExecutor
from contextlib import asynccontextmanager
from http.client import HTTPConnection
from threading import Event
from unittest.mock import patch

import uvicorn
from fastapi import FastAPI

from examples.openwebui.listeners import CHAT_PATH
from examples.openwebui.listeners import serve_on_both


def get(port, path, headers=None):
    client = HTTPConnection('127.0.0.1', port, timeout=5)
    try:
        client.request('GET', path, headers=headers or {})
        response = client.getresponse()
        response.read()
        return response.status
    finally:
        client.close()


class ListenerTests(unittest.TestCase):
    def test_socket_isolation_and_shared_lifespan(self):
        with socket.create_server(('127.0.0.1', 0)) as a, socket.create_server(('127.0.0.1', 0)) as b:
            public, private = a.getsockname()[1], b.getsockname()[1]
        self.assertNotEqual(public, private)
        events = []
        ready = Event()
        servers = []
        server_type = uvicorn.Server

        @asynccontextmanager
        async def lifecycle(app):
            events.append('start')
            ready.set()
            yield
            events.append('stop')

        def app_factory():
            events.append('factory')
            app = FastAPI(lifespan=lifecycle)

            @app.get('/{path:path}')
            async def host(path: str):
                return path

            return app

        def capture(config):
            server = server_type(config)
            servers.append(server)
            return server

        options = dict(port=public, host='127.0.0.1', factory=True, workers=1, log_level='error')
        with ThreadPoolExecutor(max_workers=1) as pool, patch.object(uvicorn, 'Server', capture):
            future = pool.submit(serve_on_both, app_factory, private, options)
            try:
                self.assertTrue(ready.wait(5))
                spoofed = {'Host': f'127.0.0.1:{private}', 'X-Forwarded-Port': str(private)}
                self.assertEqual(get(public, '/health'), 200)
                self.assertEqual(get(public, CHAT_PATH), 404)
                self.assertEqual(get(public, CHAT_PATH + '/v1/chats', spoofed), 404)
                self.assertEqual(get(private, '/health'), 404)
                self.assertEqual(get(private, '/api/visionnaire/chatty'), 404)
                self.assertEqual(get(private, CHAT_PATH + '/v1/chats', {'Host': 'frontend.example'}), 200)
            finally:
                if servers:
                    servers[0].should_exit = True
            future.result(timeout=6)
        self.assertEqual(events, ['factory', 'start', 'stop'])
        with socket.create_server(('127.0.0.1', public)), socket.create_server(('127.0.0.1', private)):
            pass

    def test_failed_private_bind_releases_public_port_before_startup(self):
        with socket.create_server(('127.0.0.1', 0)) as occupied:
            private = occupied.getsockname()[1]
            with socket.create_server(('127.0.0.1', 0)) as available:
                public = available.getsockname()[1]
            with self.assertRaises(OSError):
                serve_on_both(self.fail, private, {'port': public, 'factory': True})
            with socket.create_server(('127.0.0.1', public)):
                pass
