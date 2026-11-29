"""Verify progress through the same stock WebUI socket and chat reload API as the browser."""

import time
from queue import Empty, Queue

import httpx
import socketio


def check_streaming_turn(body, headers, answer, model_started, release_model):
    base = "http://127.0.0.1:18080"
    room, reply = body["chat_id"], body["id"]
    events = Queue()
    stage = "正在理解與安排工作"

    def receive(event):
        if event.get("chat_id") == room and event.get("message_id") == reply:
            events.put(event["data"])

    def connect():
        socket = socketio.Client(reconnection=False)
        socket.on("events", receive)
        socket.connect(
            base,
            transports=["websocket"],
            socketio_path="/ws/socket.io",
            auth={"token": headers["Authorization"].removeprefix("Bearer ")},
        )
        return socket

    def await_event(predicate):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            try:
                event = events.get(timeout=max(0, deadline - time.monotonic()))
            except Empty:
                break
            if predicate(event):
                return event
        raise AssertionError(
            "Expected chat progress was not delivered to the browser socket"
        )

    def reloaded(client, predicate):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            response = client.get(f"/api/v1/chats/{room}")
            response.raise_for_status()
            message = response.json()["chat"]["history"]["messages"].get(reply, {})
            if predicate(message):
                return message
            time.sleep(0.1)
        raise AssertionError(
            "Chat reload did not contain the observed status or answer"
        )

    with httpx.Client(
        base_url=base, headers=headers, trust_env=False, timeout=10
    ) as client:
        socket = connect()
        try:
            submitted = client.post(
                "/api/chat/completions",
                json={**body, "stream": True, "session_id": socket.get_sid()},
            )
            submitted.raise_for_status()
            assert submitted.json()["task_ids"]
            assert model_started.wait(8), "worker never reached the paused test model"
            await_event(
                lambda e: (
                    e.get("type") == "status"
                    and e["data"].get("description") == stage
                    and e["data"].get("done") is False
                )
            )
            # Disconnect the live client and reopen the conversation while the model is still paused.
            socket.disconnect()
            message = reloaded(
                client,
                lambda m: any(
                    s.get("description") == stage and s.get("done") is False
                    for s in m.get("statusHistory", [])
                ),
            )
            assert not message.get("done") and answer not in message.get("content", "")
            socket = connect()
            release_model.set()
            await_event(
                lambda e: e.get("type") == "status" and e["data"].get("done") is True
            )
            final = reloaded(
                client, lambda m: m.get("done") and answer in m.get("content", "")
            )
            assert stage not in final["content"]
        finally:
            release_model.set()
            socket.disconnect()
    print(
        "Stock chat socket showed live worker progress; reload retained it and reconnect delivered the final answer.",
        flush=True,
    )
