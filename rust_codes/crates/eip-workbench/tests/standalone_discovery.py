"""Verify hourly discovery against an isolated stock WebUI, PostgreSQL and Netask."""

import json
from pathlib import Path
import threading
import time

from cryptography.fernet import Fernet


def check(env, db, nc, users, get, post, start, stop, workbench):
    # The discovery deployment and full executor share one PostgreSQL lease.
    # Seed an opted-in binding through the normal owner-authenticated route.
    body = dict(
        account="first",
        password="synthetic-password",
        accept_http=True,
        save_credentials=True,
        enable_auto=True,
    )
    assert post("link", body).is_success
    stop(workbench)
    owner = users["alice"][0]
    due = "UPDATE eip_native_fixture.accounts SET next_run=0 WHERE owner=%s"
    db.execute(due, (owner,))
    lease_key = "eip_native_fixture:workflow_scheduler"
    db.execute("SELECT pg_advisory_lock(hashtextextended(%s,0))", (lease_key,))
    env["EIP_STANDALONE_DISCOVERY"] = "true"
    workbench = start()

    def wait_for(check):
        deadline = time.monotonic() + 35
        while not check():
            assert time.monotonic() < deadline, "timed out waiting for scheduler"
            time.sleep(0.3)

    def scheduler():
        return get("health", "admin").json()["workers"]["scheduler"]

    wait_for(lambda: scheduler()["status"] == "standby")
    assert (
        db.execute(
            "SELECT next_run FROM eip_native_fixture.accounts WHERE owner=%s", (owner,)
        ).fetchone()[0]
        == 0
    )
    db.execute("SELECT pg_advisory_unlock(hashtextextended(%s,0))", (lease_key,))
    wait_for(lambda: scheduler()["successes"] == 1)
    assert scheduler()["mode"] == "discovery"

    def discovered():
        return db.execute(
            "SELECT id,phase FROM eip_native_fixture.tasks WHERE owner=%s AND document_id='99'",
            (owner,),
        ).fetchall()

    first = discovered()
    assert len(first) == 1 and first[0][1] == "discovered"
    stop(workbench)
    db.execute(due, (owner,))
    workbench = start()
    wait_for(lambda: scheduler()["successes"] == 1)
    assert discovered() == first
    assert (
        db.execute(
            "SELECT message FROM eip_native_fixture.accounts WHERE owner=%s", (owner,)
        ).fetchone()[0]
        == "已掃描 1 份公文，新增 0 筆待處理紀錄。"
    )
    # Simulate a process crash during the first folder. Restart without
    # adjusting next_run; the interrupted read must already be eligible.
    stop(workbench)
    entered, release = threading.Event(), threading.Event()
    nc.scan_gate = (entered, release)
    db.execute(due, (owner,))
    workbench = start()
    try:
        assert entered.wait(15)
        workbench.kill()
        workbench.wait(timeout=10)
    finally:
        nc.scan_gate = None
        release.set()
    workbench = start()
    wait_for(lambda: scheduler()["successes"] == 1)
    assert discovered() == first
    # Removing only the lease connection mid-fetch must fence the old writer,
    # even though its independent WebUI, Netask and catalogue connections live on.
    stop(workbench)
    entered, release = threading.Event(), threading.Event()
    nc.scan_gate = (entered, release)
    nc.flow_id = "101"
    db.execute(due, (owner,))
    workbench = start()
    try:
        assert entered.wait(15)
        killed = db.execute(
            """
            SELECT pg_terminate_backend(pid) FROM pg_locks
            WHERE locktype='advisory' AND granted AND objsubid=1
              AND database=(SELECT oid FROM pg_database WHERE datname=current_database())
              AND classid::bigint=((hashtextextended(%s,0) >> 32) & 4294967295)
              AND objid::bigint=(hashtextextended(%s,0) & 4294967295)
        """,
            (lease_key, lease_key),
        ).fetchall()
        assert killed == [(True,)]
        db.execute("SELECT pg_advisory_lock(hashtextextended(%s,0))", (lease_key,))
    finally:
        nc.scan_gate = None
        release.set()
    wait_for(lambda: scheduler()["status"] == "backoff")
    assert (
        db.execute(
            "SELECT next_run FROM eip_native_fixture.accounts WHERE owner=%s", (owner,)
        ).fetchone()[0]
        == 0
    )
    assert not db.execute(
        "SELECT 1 FROM eip_native_fixture.tasks WHERE owner=%s AND document_id='101'", (owner,)
    ).fetchone()
    db.execute("SELECT pg_advisory_unlock(hashtextextended(%s,0))", (lease_key,))
    # A pause between the Netask response and the queue commit fences the entire scan.
    saved = db.execute(
        "SELECT payload FROM eip_native_fixture.tasks WHERE id=%s", (first[0][0],)
    ).fetchone()[0]
    envelope = json.loads(
        Fernet(Path(env["EIP_AUTOMATION_KEY_FILE"]).read_bytes()).decrypt(bytes(saved))
    )
    assert envelope["owner"] == owner and envelope["value"]["document"]["folder"] == "inbox"
    stop(workbench)
    entered, release = threading.Event(), threading.Event()
    nc.scan_gate = (entered, release)
    nc.flow_id = "100"
    db.execute(due, (owner,))
    workbench = start()
    try:
        assert entered.wait(15)
        assert post("automatic/pause", {}).json() == {"paused": True}
    finally:
        release.set()
    wait_for(lambda: scheduler()["failures"] == 1)
    assert not db.execute(
        "SELECT 1 FROM eip_native_fixture.tasks WHERE owner=%s AND document_id='100'", (owner,)
    ).fetchone()
    assert db.execute(
        "SELECT enabled,message FROM eip_native_fixture.accounts WHERE owner=%s", (owner,)
    ).fetchone() == (False, "已暫停")
    nc.scan_gate = None
    # Loss of the WebUI role must revoke this binding before a future Netask login.
    assert post("link", body).is_success
    stop(workbench)
    db.execute('UPDATE "user" SET role=%s WHERE id=%s', ("pending", owner))
    db.execute(due, (owner,))
    workbench = start()
    wait_for(lambda: scheduler()["failures"] == 1)
    assert not db.execute(
        "SELECT enabled FROM eip_native_fixture.accounts WHERE owner=%s", (owner,)
    ).fetchone()[0]
    db.execute('UPDATE "user" SET role=%s WHERE id=%s', ("user", owner))
    print(
        "Standalone Rust hourly discovery verified lease handover, encrypted queue, restart deduplication, pause during fetch and WebUI role revocation.",
        flush=True,
    )

    # All seven accounts become due together, using the normal four-slot workbench.
    stop(workbench)
    env["EIP_STANDALONE_DISCOVERY"] = "false"
    workbench = start()
    batch = [name for name in users if name.startswith("scan")]
    assert len(batch) == 7
    for name in batch:
        assert post("link", {**body, "account": name}, name).is_success
    stop(workbench)
    nc.load_test = True
    nc.load_lock = threading.Lock()
    nc.inbox_requests = []
    nc.four_accounts = threading.Event()
    nc.release_accounts = threading.Event()
    env["EIP_STANDALONE_DISCOVERY"] = "true"
    owners = [users[name][0] for name in batch]
    db.execute("UPDATE eip_native_fixture.accounts SET next_run=0 WHERE owner=ANY(%s)", (owners,))
    workbench = start()
    try:
        assert nc.four_accounts.wait(12)
        assert scheduler()["active_accounts"] == 4 and len(nc.inbox_requests) == 4
    finally:
        nc.release_accounts.set()
    wait_for(lambda: scheduler()["successes"] == 7)
    assert len(nc.inbox_requests) == len(set(nc.inbox_requests)) == 7
    rows = db.execute(
        "SELECT owner, count(*) FROM eip_native_fixture.tasks WHERE owner=ANY(%s) GROUP BY owner",
        (owners,),
    ).fetchall()
    assert dict(rows) == dict.fromkeys(owners, 1)
    print(
        "Seven independent EIP accounts finished one scan each with four simultaneous account slots.",
        flush=True,
    )

    # A damaged existing record in one owner's snapshot must roll back the
    # preceding new document for that owner, without losing other accounts.
    stop(workbench)
    nc.extra_flow = True
    db.execute(
        "UPDATE eip_native_fixture.tasks SET payload=%s WHERE owner=%s",
        (b"corrupt-fixture", owners[0]),
    )
    db.execute("UPDATE eip_native_fixture.accounts SET next_run=0 WHERE owner=ANY(%s)", (owners,))
    workbench = start()
    wait_for(lambda: scheduler()["successes"] == 6 and scheduler()["failures"] == 1)
    extra = db.execute(
        "SELECT owner FROM eip_native_fixture.tasks WHERE document_id='110'"
    ).fetchall()
    assert {row[0] for row in extra} == set(owners[1:])
    assert db.execute(
        "SELECT failures,next_run>extract(epoch FROM now()) FROM eip_native_fixture.accounts WHERE owner=%s",
        (owners[0],),
    ).fetchone() == (1, True)
    print(
        "A defective encrypted record rolled back its whole snapshot; six other accounts committed their scans.",
        flush=True,
    )
    return workbench
