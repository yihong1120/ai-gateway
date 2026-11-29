"""Exercise encrypted native worker continuations in the scratch schema."""

from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
import time

from cryptography.fernet import Fernet
import psycopg

exe = Path(__file__).resolve().parents[3] / "target/debug/document-continuation"
cipher = Fernet(Path(os.environ["EIP_TEST_KEY"]).read_bytes())
dsn = os.environ["EIP_TEST_DSN"]


def run(*args, owner="alice", chat="saved-chat", payload=None, ok=True):
    result = subprocess.run(
        [exe, "--owner", owner, "--chat", chat, *map(str, args)],
        input=json.dumps(payload),
        text=True,
        capture_output=True,
    )
    assert (result.returncode == 0) == ok, (args, result.stderr)
    return json.loads(result.stdout) if ok else None


payload = {
    "calendar_rows": [{"Name": "王"}],
    "job_plan": {},
    "selected_deadline_indices": [[2, 0]],
    "unresolved_operation_index": 1,
    "source_file_ids": ["owned-source"],
    "csv_base_name": "待確認",
    "batch_mode": False,
}
record = run("put", "fixture", "--ttl", 60, payload=payload)
generation = record["generation"]
with psycopg.connect(dsn) as db:
    raw = db.execute(
        "SELECT payload FROM eip_contract.pending_clarifications WHERE owner='alice'"
    ).fetchone()[0]
    assert json.loads(json.loads(cipher.decrypt(bytes(raw)))["value"])[
        "source_file_ids"
    ] == ["owned-source"]
assert run("get", owner="bob") is None
assert run("get", chat="other") is None
assert run("claim", "wrong") is None
with ThreadPoolExecutor(2) as pool:
    claims = list(
        pool.map(
            lambda _: run("claim", "fixture", "--generation", generation), range(2)
        )
    )
assert claims.count(None) == 1
claimed = next(v for v in claims if v)
assert run("get") is None and run("review") == claimed
assert run("advance", generation, payload=payload) is False
assert run("advance", claimed["generation"], payload=payload) is True
next_claim = run("claim", "fixture")
assert run("finalize", claimed["generation"]) is False
assert run("finalize", next_claim["generation"]) is True
assert run("review") is None
with psycopg.connect(dsn) as db:
    sql = "INSERT INTO eip_contract.pending_clarifications(owner,chat,fingerprint,payload,created_at,expires_at) VALUES ('alice','saved-chat','python',%s,%s,%s)"
    envelope = {"owner": "alice", "value": json.dumps(payload)}
    db.execute(
        sql,
        (cipher.encrypt(json.dumps(envelope).encode()), time.time(), time.time() + 60),
    )
record = run("get")
assert record["payload"]["csv_base_name"] == "待確認"
new = run("put", "new", "--ttl", 30, payload=payload)
assert run("discard", "--generation", record["generation"]) is False
assert run("discard", "--generation", new["generation"]) is True
with psycopg.connect(dsn) as db:
    db.execute(
        sql,
        (
            cipher.encrypt(b'{"owner":"other","value":{}}'),
            time.time(),
            time.time() + 60,
        ),
    )
run("claim", "python", ok=False)
with psycopg.connect(dsn) as db:
    assert (
        db.execute(
            "SELECT claimed FROM eip_contract.pending_clarifications"
        ).fetchone()[0]
        is False
    )
print(
    "Native document worker resume/cancellation passed with Python Fernet interoperability and concurrent process claims."
)
