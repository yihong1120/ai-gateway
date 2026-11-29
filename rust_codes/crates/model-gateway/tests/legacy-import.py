"""Compare the offline registry's exact Python snapshot digest with the native CLI."""

import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory


def main(binary, dsn):
    schema = "company_ai_access_import_test"
    with TemporaryDirectory() as private:
        state = Path(private)
        (state / "access.key").write_bytes(
            b"ODg4ODg4ODg4ODg4ODg4ODg4ODg4ODg4ODg4ODg4ODg="
        )
        (state / "access.key").chmod(0o600)
        source = state / "access.sqlite3"
        with sqlite3.connect(source) as db:
            db.executescript("""
                CREATE TABLE records(kind text, id text, subject text, data text);
                CREATE TABLE audit(seq integer, at integer, event text, subject text,device text);
                CREATE TABLE limits(id text,count integer,until integer);
            """)
            subject = "合成🦀"
            db.execute(
                "INSERT INTO records VALUES(?,?,?,?)",
                (
                    "device",
                    "dev",
                    subject,
                    json.dumps({"id": "dev", "subject": subject}, ensure_ascii=False),
                ),
            )
            db.execute(
                "INSERT INTO audit VALUES(1,2,?,?,?)", ("enroll", subject, "dev")
            )
            db.execute("INSERT INTO limits VALUES(?,?,?)", ("limit", 1, 3))
            db.row_factory = sqlite3.Row
            frozen = {
                name: [dict(row) for row in db.execute("SELECT * FROM " + name)]
                for name in ("records", "audit", "limits")
            }
        source.chmod(0o600)
        expected = hashlib.sha256(
            json.dumps(frozen, sort_keys=True, separators=(",", ":")).encode()
        ).hexdigest()
        before = source.read_bytes()
        cfg = {
            "PATH": os.environ["PATH"],
            "AI_ACCESS_DATABASE_URL": dsn,
            "AI_ACCESS_DB_SCHEMA": schema,
            "AI_ACCESS_STATE_DIR": private,
        }

        def run(*args):
            return subprocess.run(
                [binary, "import-sqlite", *args], env=cfg, capture_output=True
            )

        def value(*args):
            result = run(*args)
            assert result.returncode == 0, result.stderr
            return json.loads(result.stdout)

        preview = value()
        assert preview == {
            "applied": False,
            "snapshot_sha256": expected,
            "counts": {"records": 1, "audit": 1, "limits": 1},
        }, preview
        assert value("--apply") == preview | {"applied": True}
        assert value("--apply") == preview | {"applied": True, "already_imported": True}
        assert source.read_bytes() == before
        with sqlite3.connect(source) as db:
            db.execute("UPDATE limits SET count=2")
        assert run("--apply").returncode != 0
        with sqlite3.connect(source) as db:
            db.execute("UPDATE records SET id=?", ("wrong",))
        assert run().returncode != 0
        source.chmod(0o644)
        assert run().returncode != 0
        print(
            "SQLite dry run, Python digest, verified PostgreSQL copy, idempotence and mismatches passed."
        )


if __name__ == "__main__":
    main(*sys.argv[1:])
