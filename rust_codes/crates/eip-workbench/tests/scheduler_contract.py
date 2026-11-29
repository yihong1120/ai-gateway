"""Run the hourly Rust scheduler and deployed Python journal in a disposable cluster."""

import asyncio
from contextlib import ExitStack, suppress
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace

workspace = Path(__file__).resolve().parents[3]
sys.path[:0] = [
    str(workspace.parent),
    str(Path(__file__).resolve().parents[1] / "host"),
]
os.environ["RUST_EIP_BIN_DIR"] = str(workspace / "target/debug")
from tests.eip_webui import load_application_modules

load_application_modules()
from examples.official_document_workflow.infrastructure.storage.automation_store import (
    AutomationStore,
)
from examples.official_document_workflow.infrastructure.storage.state import Journal
from examples.shared.runtime.workers import LeaseBusy, WorkerHealth
from native_scheduler import NativeScheduler


async def test(root, stack):
    server = root / "socket"
    server.mkdir()
    pg = Path(subprocess.check_output(["pg_config", "--bindir"], text=True).strip())
    subprocess.run(
        [
            pg / "initdb",
            "-D",
            root / "db",
            "-U",
            "fixture",
            "--auth-host=reject",
            "--auth-local=trust",
            "--encoding=UTF8",
            "--no-locale",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    subprocess.run(
        [
            pg / "pg_ctl",
            "-D",
            root / "db",
            "-l",
            root / "log",
            "-o",
            f"-c listen_addresses='' -k {server} -p 15432",
            "-w",
            "start",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    stack.callback(
        subprocess.run,
        [pg / "pg_ctl", "-D", root / "db", "-m", "immediate", "stop"],
        stdout=subprocess.DEVNULL,
    )
    dsn = f"postgresql://fixture@localhost:15432/postgres?host={server}"
    schema = "eip_scheduler_fixture"
    key = root / "fernet"
    db = AutomationStore(key, dsn=dsn, schema=schema)
    journal = Journal(dsn=dsn, schema=schema)
    owners = ("alice", "bob", "charlie", "disabled")
    for owner in owners:
        db.bind(
            owner,
            "eip-" + owner,
            owner,
            "fixture-password",
            enable_auto=owner != "disabled",
        )
    with db.db() as conn:
        conn.execute("UPDATE accounts SET next_run=0")
        for phase in (
            "processing",
            "downloading",
            "importing",
            "assigning_projects",
            "attaching",
            "discovered",
            "downloaded",
            "converted",
            "done",
        ):
            conn.execute(
                "INSERT INTO tasks(id,owner,identity,document_id,phase,payload,updated,retry_at) VALUES (%s,%s,%s,%s,%s,%s,%s,%s)",
                (
                    phase,
                    "alice",
                    "eip-alice",
                    phase,
                    phase,
                    db.encode("alice", {"source_ids": ["old"]}),
                    0,
                    1 if phase in ("downloaded", "converted") else 0,
                ),
            )

    def resources():
        return SimpleNamespace(
            settings=SimpleNamespace(key=key, dsn=dsn, schema=schema),
            store=db,
            journal=journal,
            state=SimpleNamespace(
                automatic_tasks={}, processing=SimpleNamespace(limit=2)
            ),
            health={"scheduler": WorkerHealth()},
        )

    release = asyncio.Event()
    entered = asyncio.Event()
    third = asyncio.Event()
    running = set()
    order = []

    class Account:
        async def run(self, owner, generation):
            assert db.active(owner, generation)
            assert owner not in running
            order.append(owner)
            running.add(owner)
            try:
                if len(running) == 2:
                    entered.set()
                if owner == "charlie":
                    third.set()
                await release.wait()
                if owner == "alice":
                    raise ValueError("private failure details must stay private")
                db.finish(owner, generation, "fixture finished")
            finally:
                running.remove(owner)

    async with journal.scheduler_lock():
        try:
            await NativeScheduler(resources(), Account()).run()
        except LeaseBusy:
            pass
        else:
            raise AssertionError("native worker was able to take Python lease")
        assert order == []
        with db.db() as conn:
            assert (
                conn.execute(
                    "SELECT phase FROM tasks WHERE id='processing'"
                ).fetchone()["phase"]
                == "processing"
            )
    r = resources()
    scheduler = asyncio.create_task(NativeScheduler(r, Account()).run())
    try:
        await asyncio.wait_for(entered.wait(), 5)
        assert order == ["alice", "bob"]
        try:
            async with journal.scheduler_lock():
                raise AssertionError("Python worker was able to take native lease")
        except LeaseBusy:
            pass
        with db.db() as conn:
            for row in conn.execute("SELECT * FROM tasks"):
                transitioned = row["id"] not in ("done", "discovered")
                assert row["phase"] == ("needs_review" if transitioned else row["id"])
                payload = db.decode(row["owner"], row["payload"])
                assert (
                    payload["source_ids"] == ["old"]
                    and ("notice" in payload) == transitioned
                )
            records = {
                row["owner"]: row for row in conn.execute("SELECT * FROM accounts")
            }
            assert all(
                records[name]["next_run"] - records[name]["last_run"] == 3600
                for name in ("alice", "bob")
            )
            assert (
                records["charlie"]["next_run"] == 0
                and records["disabled"]["next_run"] == 0
            )
        release.set()
        await asyncio.wait_for(third.wait(), 5)
        for _ in range(100):
            state = db.account("alice")
            if (
                state["failures"] == 1
                and db.account("charlie")["message"] == "fixture finished"
            ):
                break
            await asyncio.sleep(0.02)
        assert state["message"] == "本輪已中止（ValueError）；失敗文件不自動重試。"
        assert (
            db.account("bob")["failures"] == 0
            and db.account("disabled")["next_run"] == 0
        )
        assert len(order) == 3 and r.health["scheduler"].successes > 0
    finally:
        scheduler.cancel()
        with suppress(asyncio.CancelledError):
            await scheduler
    assert not r.state.automatic_tasks
    async with journal.scheduler_lock():
        pass
    from automatic_contract import check, check_round

    await check(db, workspace, key)
    await check_round(db, journal, workspace, key)
    print(
        "Rust scheduler passed shared lease, encrypted recovery, bounded hourly claims, failure isolation and graceful cancellation."
    )


with TemporaryDirectory(prefix="eip-scheduler-") as directory, ExitStack() as stack:
    asyncio.run(test(Path(directory), stack))
