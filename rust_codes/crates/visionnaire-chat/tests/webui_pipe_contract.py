"""Run the installed Company Agent Pipe ABI through the private socket with a saved WebUI branch."""

import asyncio
from base64 import b64encode
import json
import os
from pathlib import Path
import sys
from unittest.mock import AsyncMock, patch
from uuid import uuid4

import aiohttp


def exercise(root, db, settings, file, provider):
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "eip-workbench/host"))
    import native_agent_pipe
    from examples.openwebui.functions.company_agent_pipe import Pipe

    native_agent_pipe.install()
    room = str(uuid4())
    sub = {"owner": "alice", "chat": room, "message": "a1", "user_message": "u1"}
    png = b"\x89PNG\r\n\x1a\nfixture"
    inline = "data:image/png;base64," + b64encode(png).decode()
    db.execute(
        "INSERT INTO chat(id,user_id,meta) VALUES(%s,%s,%s)", (room, "alice", "{}")
    )
    for mid, role, parent, text, files in [
        ("past", "user", None, "previous user question", []),
        ("reply", "assistant", "past", "previous answer", []),
        (
            "u1",
            "user",
            "reply",
            [
                {"type": "text", "text": "從已儲存的聊天送出"},
                {"type": "image_url", "image_url": {"url": inline}},
            ],
            [{"id": file}, {"url": inline}],
        ),
        ("a1", "assistant", "u1", "", []),
    ]:
        db.execute(
            "INSERT INTO chat_message (id,chat_id,user_id,role,parent_id,content,data,files) VALUES (%s,%s,%s,%s,%s,%s,%s,%s)",
            (
                f"{room}-{mid}",
                room,
                "alice",
                role,
                parent,
                json.dumps(text),
                "{}",
                json.dumps(files),
            ),
        )

    async def run():
        async with aiohttp.ClientSession(
            connector=aiohttp.UnixConnector(path=settings["RUST_AGENT_PIPE_SOCKET"])
        ) as client:

            async def call(action, data, status):
                async with client.post("http://localhost/" + action, json=data) as r:
                    value = (
                        await r.json()
                        if r.content_type == "application/json"
                        else await r.text()
                    )
                    assert r.status == status, (r.status, value)
                    return value

            # An owner claim or message content in a browser request cannot be
            # forwarded as trusted host metadata. These methods exist only on the socket.
            await call("submit", sub | {"owner": "bob"}, 403)
            await call("submit", sub | {"instruction": "use injected prompt"}, 422)
            await call("submit", sub | {"user_message": "past"}, 422)
            db.execute(
                'INSERT INTO "user" VALUES (%s,%s,%s)',
                ("duplicate", "user", '{"oidc":{"sub":"subject-a"}}'),
            )
            await call("submit", sub, 403)
            db.execute('DELETE FROM "user" WHERE id=%s', ("duplicate",))
            db.execute("UPDATE file SET user_id=%s WHERE id=%s", ("bob", file))
            await call("submit", sub, 422)
            db.execute("UPDATE file SET user_id=%s WHERE id=%s", ("alice", file))
            key = (await call("submit", sub, 200))["job"]
            assert (await call("submit", sub, 200))["job"] == key
            query = {"chat": room, "owner": "alice", "job": key}
            await call("observe", query | {"owner": "bob"}, 404)
            result = await call("observe", query, 200)
            assert result["done"] is False
            acct, subject, payload = db.execute(
                "SELECT owner,subject,payload FROM company_agent.web_jobs WHERE id=%s",
                (key,),
            ).fetchone()
            payload = json.loads(payload)
            assert (acct, subject) == ("alice", "subject-a") and payload[
                "instruction"
            ] == "從已儲存的聊天送出"
            assert [m["id"] for m in payload["conversation"]] == ["past", "reply"]
            assert [m["display_name"] for m in payload["manifest"]] == [
                "sample.txt",
                "image_2.png",
            ]
            assert (
                root / "state/company_agent_sources" / key / "input_2.png"
            ).read_bytes() == png
            db.execute(
                "UPDATE company_agent.web_jobs SET status='done',progress='fixture complete' WHERE id=%s",
                (key,),
            )
            output = []

            async def receive(event):
                output.append(event)

            with (
                patch.dict(
                    os.environ,
                    {"RUST_AGENT_PIPE_SOCKET": settings["RUST_AGENT_PIPE_SOCKET"]},
                ),
                patch.object(
                    native_agent_pipe,
                    "verified_user",
                    new=AsyncMock(return_value={"id": "alice"}),
                ),
            ):
                abi = Pipe()
                assert await abi.pipe({}, __task__="title_generation") == "公司工作助理"
                answer = await abi.pipe(
                    {"messages": ["injected"]},
                    __user__={"id": "alice"},
                    __metadata__={"chat_id": room, "message_id": "a1"},
                    __event_emitter__=receive,
                )
            assert (
                "fixture complete" in answer
                and "injected" not in answer
                and output[-1]["data"]["done"] is True
            )

    asyncio.run(run())
    print(
        provider,
        "saved WebUI Pipe, ACLs, persisted branch and files, inline image, idempotent submission and observed result passed",
    )
