"""Serve the browser and BFF on separate loopback sockets of one WebUI instance."""
from __future__ import annotations

import socket
from contextlib import ExitStack

import uvicorn
from starlette.responses import JSONResponse

CHAT_PATH = '/api/visionnaire/chat'


class VisionnaireListener:
    def __init__(self, app, private_port):
        self.app = app
        self.private_port = private_port

    async def __call__(self, scope, receive, send):
        if scope['type'] in {'http', 'websocket'}:
            path = scope['path']
            chat = path == CHAT_PATH or path.startswith(CHAT_PATH + '/')
            # Uvicorn fills "server" from the transport's local socket. Host and
            # forwarded headers can be supplied by a browser and do not select a listener.
            private = scope.get('server') == ('127.0.0.1', self.private_port)
            if chat != private:
                if scope['type'] == 'websocket':
                    await send({'type': 'websocket.close', 'code': 1008})
                else:
                    await JSONResponse({'detail': 'Not Found'}, 404, headers={'Cache-Control': 'no-store'})(
                        scope, receive, send,
                    )
                return
        await self.app(scope, receive, send)


def serve_on_both(factory, private_port, options):
    public_port = options['port']
    if not 1 <= private_port <= 65535 or not 1 <= public_port <= 65535 or public_port == private_port:
        raise ValueError('WebUI and Visionnaire must use two distinct TCP ports between 1 and 65535.')
    config = uvicorn.Config(lambda: VisionnaireListener(factory(), private_port), **options)
    server = uvicorn.Server(config)
    with ExitStack() as stack:
        sockets = [
            stack.enter_context(socket.create_server(('127.0.0.1', port), backlog=config.backlog))
            for port in (public_port, private_port)
        ]
        server.run(sockets=sockets)
        if not server.started:
            raise SystemExit(3)
