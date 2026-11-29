"""Publish durable results through the native worker against disposable WebUI tables."""

import json
import os
from pathlib import Path
import socketserver
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread

import psycopg

ROOT = Path(__file__).resolve().parents[4]
sys.path[:0] = [str(ROOT), str(ROOT / "rust_codes/tests")]
from postgres_fixture import postgres


def exercise(dsn, root):
    binary = ROOT / "rust_codes/target/debug"
    schema = "company_agent_outbox"
    settings = {
        "PATH": os.environ["PATH"],
        "DATABASE_URL": dsn,
        "COMPANY_AGENT_DB_SCHEMA": schema,
        "COMPANY_AGENT_CONFIG": str(root / "config.json"),
        "DATA_DIR": str(root / "webui"),
        "OPENAI_API_BASE_URLS": "http://127.0.0.1:1/v1",
        "OPENAI_API_KEYS": "test-only",
        "RUST_AGENT_WEBUI_EVENT_SOCKET": str(root / "events.sock"),
    }
    (root / "config.json").write_text(json.dumps({"orchestration_mode": "chat"}))
    for step in ("upgrade", "init-keys"):
        subprocess.run(
            [binary / "workflow-schema", "agent", step], env=settings, check=True
        )

    def drain():
        subprocess.run(
            [binary / "company-agent-worker", "--native-only", "--drain"],
            env=settings,
            check=True,
            timeout=20,
        )

    with psycopg.connect(dsn, autocommit=True) as db:
        db.execute("SET search_path TO company_agent_outbox, public")
        db.execute(
            "CREATE TABLE public.chat(id text primary key,user_id text,meta json,updated_at bigint)"
        )
        db.execute(
            "CREATE TABLE public.chat_message(id text primary key,chat_id text,role text,content json,data json,output json,done boolean,status_history json,updated_at bigint)"
        )
        db.execute(
            "INSERT INTO public.chat VALUES(%s,%s,%s,0)",
            ("room", "alice", '{"visionnaire_company_agent":true}'),
        )
        for mid, text, role in [
            ("accepted", "", "assistant"),
            ("alias", "工作已接收，/agents?job=j", "assistant"),
            ("other", "hand-written", "assistant"),
            ("human", "", "user"),
            ("private", "", "assistant"),
        ]:
            db.execute(
                "INSERT INTO public.chat_message(id,chat_id,role,content,data,status_history) VALUES (%s,'room',%s,%s,'{}','null')",
                ("room-" + mid, role, json.dumps(text, ensure_ascii=False)),
            )
        db.execute(
            "INSERT INTO jobs(id,owner,status,result,created) VALUES('engine','alice','done',%s,0)",
            (json.dumps({"answer": "會議完成。", "graph_version": 31}),),
        )
        for job, owner, mid, aliases, engine in [
            (
                "j",
                "alice",
                "accepted",
                ["alias", "human", "other", "deleted"],
                "engine",
            ),
            ("foreign", "bob", "private", [], None),
        ]:
            db.execute(
                "INSERT INTO web_jobs(id,owner,subject,chat,request_id,request_hash,status,payload,engine_job,progress,created,request_aliases) VALUES (%s,%s,'sub','room',%s,'hash','done','{}',%s,'已完成',0,%s)",
                (job, owner, mid, engine, aliases),
            )
        # Simulate host failure after the WebUI commit. Restarting must only replay notifications.
        drain()
        query = "SELECT content,output,done,data,status_history FROM public.chat_message WHERE id=%s"

        def message(mid):
            return db.execute(query, ("room-" + mid,)).fetchone()

        snapshot = message("accepted")
        assert (
            snapshot[0]
            == "工作狀態：已完成\n\n會議完成。\n\n[查看工作、下載與確認操作](/agents?job=j)"
        ), snapshot
        assert (
            snapshot[1][0]["content"][0]["text"] == snapshot[0] and snapshot[2] is True
        )
        assert (
            snapshot[3]["visionnaire_content"] == "會議完成。" and len(snapshot[4]) == 1
        )
        assert message("alias")[0] == snapshot[0]
        assert (
            message("human")[0] == ""
            and message("private")[0] == ""
            and message("other")[0] == "hand-written"
            and message("deleted") is None
        )
        assert db.execute(
            "SELECT chat_failures,chat_delivered_version FROM web_jobs WHERE id='j'"
        ).fetchone() == (1, 0)
        assert db.execute(
            "SELECT chat_version=chat_delivered_version FROM web_jobs WHERE id='foreign'"
        ).fetchone() == (True,)
        captures = []

        class Receiver(socketserver.StreamRequestHandler):
            def handle(self):
                captures.append(json.loads(self.rfile.readline()))
                self.wfile.write(b'{"value":true}\n')

        with socketserver.UnixStreamServer(
            settings["RUST_AGENT_WEBUI_EVENT_SOCKET"], Receiver
        ) as server:
            os.chmod(server.server_address, 0o600)
            t = Thread(target=server.serve_forever, daemon=True)
            t.start()
            try:
                db.execute("UPDATE web_jobs SET chat_next_attempt=0 WHERE id='j'")
                drain()
                assert sorted(event["message"] for event in captures) == [
                    "accepted",
                    "alias",
                ]
                assert all(
                    set(e)
                    == {"operation", "owner", "chat", "message", "job", "revision"}
                    and e["owner"] == "alice"
                    for e in captures
                )
                assert message("accepted") == snapshot
                assert db.execute(
                    "SELECT chat_version=chat_delivered_version FROM web_jobs WHERE id='j'"
                ).fetchone() == (True,)
                drain()
                assert len(captures) == 2
            finally:
                server.shutdown()
                t.join()
    print(
        "Native outbox published owned WebUI turns and aliases, preserved unrelated and deleted turns, and retried socket delivery without duplicating database writes."
    )


if __name__ == "__main__":
    with postgres() as dsn, TemporaryDirectory() as scratch:
        exercise(dsn, Path(scratch))
