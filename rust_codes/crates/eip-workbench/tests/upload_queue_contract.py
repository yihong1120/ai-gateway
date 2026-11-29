"""Drive the genuine WebUI document Function, file ACLs and shared PostgreSQL WorkQueue."""

import asyncio
from contextlib import ExitStack
import json
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import time
from types import SimpleNamespace
from unittest.mock import patch

import psycopg

workspace = Path(__file__).resolve().parents[3]
sys.path[:0] = [
    str(workspace.parent),
    str(workspace / "tests"),
    str(workspace / "crates/eip-workbench/host"),
]
from postgres_fixture import postgres


async def contract(db, dsn, root):
    from fastapi import FastAPI
    from starlette.requests import Request
    from open_webui import functions
    from open_webui.models.users import Users
    from open_webui.models.chats import Chats, ChatForm
    from open_webui.models.files import Files, FileForm
    from company_agent.api.queue import WorkQueue
    from examples.identity.adapters.webui import verified_user
    from examples.official_document_workflow.application import background_upload
    from examples.shared.runtime.jobs import application_jobs
    from native_document_pipe import install, stock_content
    from native_document_runtime import NativeProcessor
    from native_source_groups import queue_for

    stock = stock_content()
    now = int(time.time())
    for owner, role in (("alice", "user"), ("bob", "user"), ("revoked", "pending")):
        assert await Users.insert_new_user(
            owner, owner, owner + "@fixture.invalid", role=role
        )
    db.execute(
        "INSERT INTO function(id,user_id,name,type,content,meta,valves,is_active,is_global,updated_at,created_at) VALUES ('official_document_processor','alice','documents','pipe',%s,'{}','{}',true,false,%s,%s)",
        (stock, now, now),
    )
    install()
    install()
    request = Request({"type": "http", "app": FastAPI(), "headers": []})
    pipe = await functions.get_function_module_by_id(
        request, "official_document_processor"
    )
    assert isinstance(pipe, NativeProcessor)
    with background_upload.pipe_module(stock) as module:
        assert isinstance(module.Pipe(), NativeProcessor)
    with background_upload.pipe_module("class Pipe:\n    marker = 'custom'") as module:
        assert module.Pipe.marker == "custom"
    for key, owner, name, mime in [
        ("a", "alice", "第２函.PDF", ""),
        ("b", "alice", "第10函", "application/pdf"),
        ("image", "alice", "photo.jpg", "image/jpeg"),
        ("foreign", "bob", "other.pdf", ""),
        ("office", "alice", "opaque", "application/msword"),
        ("unknown", "alice", "readme.txt", "text/plain"),
    ]:
        assert await Files.insert_new_file(
            owner,
            FileForm(
                id=key,
                filename=name,
                path="/unread-fixture/" + key,
                hash="hash-" + key,
                meta={"content_type": mime},
            ),
        )

    async def room(chat, owner, inputs):
        members = {
            "question": {
                "id": "question",
                "role": "user",
                "content": "已儲存的訊息",
                "files": [{"id": i} for i in inputs],
            },
            "answer": {"id": "answer", "role": "assistant", "parentId": "question"},
            "retry": {"id": "retry", "role": "assistant", "parentId": "question"},
        }
        assert await Chats.insert_new_chat(
            chat,
            owner,
            ChatForm(chat={"history": {"messages": members, "currentId": "answer"}}),
        )

    await room("private", "alice", ["b", "a"])
    await room("bad", "alice", ["a", "foreign"])
    await room("mixed", "alice", ["a", "image"])
    await room("unsupported", "alice", ["unknown"])
    queue = WorkQueue(root / "agent", root / "uploads", max_pending=2, max_per_user=1)
    service = SimpleNamespace(
        queue=queue, _io=asyncio.to_thread, identity=verified_user
    )

    async def observed(svc, owner, key, emitter):
        assert svc is service
        saved = await asyncio.to_thread(queue.get, owner, key)
        assert saved["kind"] == "document"
        return key

    async def submit(room, turn="answer", owner="alice"):
        return await pipe.pipe(
            {"messages": [{"role": "user", "content": "spoof"}]},
            __user__={"id": owner, "role": "admin"},
            __files__=[{"id": "foreign"}],
            __metadata__={"chat_id": room, "message_id": turn},
        )

    async def reject(coro, expected):
        try:
            await coro
        except ValueError as exc:
            assert expected in str(exc), (expected, str(exc))
        else:
            raise AssertionError("unexpected admission")

    with (
        application_jobs(service),
        patch.object(background_upload, "wait_for_result", observed),
    ):
        for room_id, owner, msg in [
            ("private", "bob", "聊天室不存在"),
            ("private", "revoked", "已啟用帳號"),
            ("bad", "alice", "非本人"),
            ("mixed", "alice", "圖片請另批"),
            ("unsupported", "alice", "自己上傳的 PDF"),
        ]:
            await reject(submit(room_id, owner=owner), msg)
        kind, owned = await pipe.sources.owned_sources(
            [
                {"id": "office"},
                {"id": "http://unread"},
                {"id": "unknown"},
                {"id": "foreign"},
                {"id": "b", "type": "collection"},
                {"id": "a"},
                {"id": "office"},
                {"id": "data:dummy"},
            ],
            "alice",
        )
        assert kind == "pdf" and {f.id for f in owned} == {"office", "a"}
        assert (
            db.execute(
                "SELECT count(*) FROM company_agent_uploads.web_jobs"
            ).fetchone()[0]
            == 0
        )
        with patch.object(
            queue,
            "submit_document",
            side_effect=AssertionError("host queue was invoked"),
        ):
            initial, same = await asyncio.gather(submit("private"), submit("private"))
        assert initial == same
        row = queue.get("alice", initial)
        payload = row["payload"]
        assert [f["id"] for f in payload["sources"]] == ["a", "b"]
        assert payload["content_hash"] == background_upload.workflow_revision(stock)
        assert row["subject"] == "document:alice" and row["status"] == "queued"

        # The old writer recognizes new rows, and the new writer recognizes an
        # alias or active job created by the old code, even at the capacity limit.
        def legacy(owner, chat, turn, **overrides):
            kw = {
                "sources": payload["sources"],
                "valves": payload["valves"],
                "content_hash": payload["content_hash"],
                **overrides,
            }
            return queue.submit_document(owner, chat, turn, **kw)

        assert legacy("alice", "private", "legacy") == initial
        assert await submit("private", "retry") == initial
        assert set(queue.get("alice", initial)["request_aliases"]) == {
            "retry",
            "legacy",
        }
        raw = json.dumps(payload, ensure_ascii=False, sort_keys=True)
        native = queue_for(
            pipe.sources.engine.DocumentUploadQueue, dsn, queue.store.schema
        )

        def write(owner, chat, turn, data=raw):
            return asyncio.to_thread(
                native.submit,
                owner,
                chat,
                turn,
                data,
                queue.max_pending,
                queue.max_per_user,
            )

        await reject(
            write("alice", "private", "legacy", raw.replace("hash-a", "changed")),
            "同一訊息附件或設定已變更",
        )
        await reject(write("alice", "other", "new"), "本人的待處理工作")
        second = legacy("bob", "another", "old-request")
        assert await write("bob", "another", "new-retry") == second
        await reject(write("third", "another", "new"), "工作佇列已滿")
        db.execute("UPDATE company_agent_uploads.web_jobs SET status='done'")
        refs = await asyncio.gather(
            *(
                write("bob", "race", f"n-{i}")
                if i % 2
                else asyncio.to_thread(legacy, "bob", "race", f"p-{i}")
                for i in range(16)
            )
        )
        assert (
            len(set(refs)) == 1
            and len(queue.get("bob", refs[0])["request_aliases"]) == 15
        )
        new = await write("alice", "private", "next")
        assert new != initial and await submit("private") == initial
        assert (
            db.execute(
                "SELECT count(*) FROM company_agent_uploads.web_jobs"
            ).fetchone()[0]
            == 4
        )
        db.execute("UPDATE file SET hash='modified-after-submission' WHERE id='a'")
        await reject(
            background_upload.execute(service, queue.get("alice", new)),
            "本次附件已變更",
        )
        db.execute("UPDATE file SET user_id='bob' WHERE id='a'")
        await reject(
            background_upload.execute(service, queue.get("alice", new)),
            "本次附件已變更",
        )
    print(
        "WebUI stock loader, background Function registry, live user/chat/file ACLs and native PostgreSQL admission passed, including cross-version replay, concurrent aliases and both capacity limits."
    )


if __name__ == "__main__":
    with TemporaryDirectory() as tmp, postgres() as dsn, ExitStack() as stack:
        root = Path(tmp)
        for name in ("static", "data", "cache", "source", "agent"):
            (root / name).mkdir(mode=0o700)
        (root / "source/static").mkdir()
        env = {
            "PATH": os.environ["PATH"],
            "HOME": tmp,
            "PYTHON_DOTENV_DISABLED": "1",
            "DATABASE_URL": dsn,
            "DATA_DIR": str(root / "data"),
            "STATIC_DIR": str(root / "static"),
            "FRONTEND_BUILD_DIR": str(root / "source"),
            "CACHE_DIR": str(root / "cache"),
            "OFFLINE_MODE": "true",
            "HF_HUB_OFFLINE": "1",
            "ENABLE_PERSISTENT_CONFIG": "false",
            "WEBUI_SECRET_KEY": "fixture-only-key",
            "WEBUI_AUTH": "true",
            "ENABLE_PIP_INSTALL_FRONTMATTER_REQUIREMENTS": "false",
            "COMPANY_AGENT_DATABASE_URL": dsn,
            "COMPANY_AGENT_DB_SCHEMA": "company_agent_uploads",
            "RUST_EIP_BIN_DIR": str(workspace / "target/debug"),
        }
        stack.enter_context(patch.dict(os.environ, env, clear=True))
        with psycopg.connect(dsn, autocommit=True) as db:
            asyncio.run(contract(db, dsn, root))
