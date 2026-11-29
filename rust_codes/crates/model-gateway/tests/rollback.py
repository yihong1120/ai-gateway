"""Offline SQLite -> HTTP PostgreSQL service -> old SQLite consumer -> new PostgreSQL schema."""
import base64
import fcntl
import hashlib
import json
import os
from pathlib import Path
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.request

from cryptography.fernet import Fernet


def main(binary, dsn):
    schema = "company_ai_access_rollback_test"
    with tempfile.TemporaryDirectory() as private:
        state = Path(private)
        key = Fernet.generate_key()
        cipher = Fernet(key)
        keyfile = state / "access.key"
        keyfile.write_bytes(key)
        keyfile.chmod(0o600)
        source, output = state / "access.sqlite3", state / "recovered.sqlite3"
        cfg = {"PATH": os.environ["PATH"], "AI_ACCESS_STATE_DIR": private,
               "AI_ACCESS_DB_SCHEMA": schema, "AI_ACCESS_DATABASE_URL": dsn}
        at = int(time.time())
        raw = "sk-rollback-test-device"
        device = {"id": "fixture-device", "subject": "member", "status": "active", "acked": True,
                  "key_box": cipher.encrypt(raw.encode()).decode(), "key_hash": hashlib.sha256(raw.encode()).hexdigest(),
                  "block_synced": False, "created_at": at - 120, "expires_at": at - 1,
                  "hard_expires_at": at + 800, "typed": [True, None, 7, 4.5, {"臺灣": "測試"}]}
        with sqlite3.connect(source) as db:
            db.executescript("""
                CREATE TABLE records(kind TEXT NOT NULL,id TEXT NOT NULL,subject TEXT NOT NULL,data TEXT NOT NULL,PRIMARY KEY(kind,id));
                CREATE TABLE audit(seq INTEGER PRIMARY KEY,at INTEGER NOT NULL,event TEXT NOT NULL,subject TEXT NOT NULL,device TEXT NOT NULL);
                CREATE TABLE limits(id TEXT PRIMARY KEY,count INTEGER NOT NULL,until INTEGER NOT NULL);
            """)
            db.execute("INSERT INTO records VALUES('device',?,?,?)", (device["id"], device["subject"], json.dumps(device)))
            db.execute("INSERT INTO audit VALUES(31,?,'enroll','member','fixture-device')", (at,))
            db.execute("INSERT INTO limits VALUES('existing-limit',3,?)", (at + 600,))
        source.chmod(0o600)
        original = source.read_bytes()

        def cli(*args, **changes):
            return subprocess.run([binary, *map(str, args)], env=cfg | changes, capture_output=True, timeout=20)

        def ok(*args, **changes):
            r = cli(*args, **changes)
            assert r.returncode == 0, r.stderr.decode()
            return json.loads(r.stdout)

        def pg(sql):
            return subprocess.run(["psql", "-XqAt", "--set", "ON_ERROR_STOP=1", dsn],
                                  input=f"SET search_path={schema};\n{sql}\n", text=True,
                                  capture_output=True, check=True).stdout.strip()

        def unavailable():
            assert cli("export-sqlite", output).returncode != 0 and not output.exists()

        ok("import-sqlite", "--apply")
        with socket.socket() as free:
            free.bind(("127.0.0.1", 0))
            port = free.getsockname()[1]
        # Directory and LiteLLM use closed, loopback-only test addresses. The real lease expiry
        # commits a revocation while retaining its sealed key for later upstream reconciliation.
        runtime = cfg | {"AI_ACCESS_LITELLM_URL":"http://127.0.0.1:1", "AI_ACCESS_MASTER_KEY":"fixture",
                         "AI_ACCESS_ORIGIN":"https://fixture.invalid", "AI_ACCESS_MODELS":"test-model",
                         "AI_ACCESS_INFERENCE_CIDRS":"127.0.0.1/32",
                         "AI_ACCESS_ISSUER":"https://127.0.0.1:1/realms/fixture", "AI_ACCESS_ROLE_CLIENT_UUID":"permissions",
                         "AI_ACCESS_REQUIRED_ROLES":"staff", "AI_ACCESS_DIRECTORY_CLIENT":"test", "AI_ACCESS_DIRECTORY_SECRET":"test",
                         "AI_ACCESS_BRIDGE_KEY":"x"*48, "AI_ACCESS_ENVIRONMENT":"test", "RUST_MODEL_GATEWAY_LISTEN":f"127.0.0.1:{port}"}
        process = subprocess.Popen([binary], env=runtime, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            for _ in range(150):
                assert process.poll() is None, "model-gateway stopped early"
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=.15):
                        break
                except OSError:
                    time.sleep(.04)
            else:
                raise AssertionError("model-gateway did not listen")
            unavailable()  # The running Rust service holds the PostgreSQL lease.
            verifier = "p" * 43
            challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
            request = urllib.request.Request(f"http://127.0.0.1:{port}/api/company-ai/device/start",
                       data=json.dumps({"device_name":"Rollback test", "code_challenge":challenge}).encode(),
                       headers={"Content-Type":"application/json"})
            with urllib.request.urlopen(request, timeout=5) as response:
                enrollment = json.load(response)["request_id"]
            for _ in range(100):
                if pg("SELECT data->>'status' FROM records WHERE id='fixture-device';") == "revoked":
                    break
                time.sleep(.03)
            else:
                raise AssertionError("service did not revoke the expired device")
        finally:
            process.terminate()
            process.wait(timeout=15)
        pg("SELECT setval(pg_get_serial_sequence('audit','seq'),100,true);")
        with (state / "service.lock").open("rb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            unavailable()  # A running original SQLite service holds its filesystem lease.
        keyfile.write_bytes(Fernet.generate_key())
        unavailable()
        keyfile.write_bytes(key)
        assert cli("export-sqlite", source).returncode != 0 and source.read_bytes() == original
        sidecar = Path(str(output) + "-wal")
        sidecar.touch(mode=0o600)
        unavailable()
        sidecar.unlink()
        # An identity or seal mismatch in the PG data fails verification before publication.
        pg("UPDATE records SET data=jsonb_set(data,'{key_hash}',to_jsonb('corrupt'::text)) WHERE id='fixture-device';")
        unavailable()
        pg(f"UPDATE records SET data=jsonb_set(data,'{{key_hash}}',to_jsonb('{device['key_hash']}'::text)) WHERE id='fixture-device';")
        report = ok("export-sqlite", output)
        assert output.stat().st_mode & 0o777 == 0o600 and source.read_bytes() == original
        assert report["counts"] == {"records":2,"audit":2,"limits":2} and report["audit_high_water"] == 100, report
        before = output.read_bytes()
        assert cli("export-sqlite", output).returncode != 0 and output.read_bytes() == before
        with sqlite3.connect(output) as recovered:
            assert recovered.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            assert {"owner","device_hash"} <= {row[1] for row in recovered.execute("PRAGMA index_list('records')")}
            (row,) = recovered.execute(
                "SELECT data FROM records WHERE kind='device' AND json_extract(data,'$.key_hash')=?", (device["key_hash"],)
            ).fetchone()
            parsed = json.loads(row)
            assert parsed["typed"] == device["typed"] and parsed["status"] == "revoked" and parsed["block_synced"] is False
            assert cipher.decrypt(parsed["key_box"].encode()).decode() == raw and raw.encode() not in before
            [(at_db,count,typ)] = recovered.execute("SELECT until,count,typeof(count) FROM limits WHERE id='existing-limit'")
            assert (at_db,count,typ) == (at+600,3,"integer")
            (new,) = recovered.execute("SELECT data FROM records WHERE kind='enrollment' AND id=?", (enrollment,)).fetchone()
            assert json.loads(new)["challenge"] == challenge and json.loads(new)["status"] == "pending"
            audit = recovered.execute("SELECT seq,event FROM audit ORDER BY seq").fetchall()
            assert audit[0] == (31,"enroll") and audit[1][0] == 32
            # Verify the legacy service can insert/commit repeatedly without recycling sequence IDs.
            recovered.execute("INSERT INTO audit(at,event,subject,device) VALUES(?,'test-delete','','')", (at,))
            assert recovered.execute("SELECT max(seq) FROM audit").fetchone() == (101,)
            recovered.execute("DELETE FROM audit WHERE seq=101")
        # Re-importing the verified rollback into a separate schema keeps the high-water mark too.
        restore = state / "reimport"
        restore.mkdir(mode=0o700)
        os.link(keyfile, restore / "access.key")
        os.link(output, restore / "access.sqlite3")
        again = schema + "_copy"
        ok("import-sqlite", "--apply", AI_ACCESS_DB_SCHEMA=again, AI_ACCESS_STATE_DIR=str(restore))
        assert pg(f"INSERT INTO {again}.audit(at,event,subject,device) VALUES(0,'new','','') RETURNING seq;") == "102"
        print("Verified offline rollback of a real enrolment and a post-cutover device revocation, audit high-water, limits, encrypted keys, lease conflicts and no-overwrite publication.")


if __name__ == "__main__":
    main(*sys.argv[1:])
