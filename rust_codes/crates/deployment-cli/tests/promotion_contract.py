"""Verify the cutover CLI against coherent receipts and the identity of a disposable PostgreSQL database."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from urllib.parse import urlencode

import psycopg

WORKSPACE = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(WORKSPACE / "tests"))
from postgres_fixture import postgres


def main():
    binary = Path(os.environ.get("GATEWAY_TEST_BIN_DIR", WORKSPACE / "target/debug")) / "ai-gateway"
    results = []
    with postgres() as dsn, TemporaryDirectory(prefix="rust-promotion-") as tmp:
        receipts = Path(tmp)
        marker = b'{"frozen":true}\n'
        (receipts / "b-final-cutover.json").write_bytes(marker)
        digest = hashlib.sha256(marker).hexdigest()
        files = receipts / "files-final.verified"
        files.write_text(digest + "  b-final-cutover.json\n")
        with psycopg.connect(dsn) as db:
            name, owner, oid = db.execute(
                "SELECT datname,pg_get_userbyid(datdba),oid FROM pg_database WHERE datname=current_database()"
            ).fetchone()
        config = receipts / "config.toml"
        config.write_text("[webui]\nDATABASE_URL=" + json.dumps(dsn) + "\n")

        def record(tag, database_oid):
            status = {"tag": tag, "mode": "promote", "state": "after", "active_databases": {"openwebui": name}}
            intent = {
                "tag": tag,
                "source_marker_sha256": digest,
                "rows": [{"profile": "openwebui", "active": name, "owner": owner, "new_oid": str(database_oid)}],
            }
            for kind, value in (("status", status), ("intent", intent)):
                (receipts / f"a-postgres-swap-{kind}-{tag}.json").write_text(json.dumps(value))

        def verify(label, ok, selected=owner):
            run = subprocess.run(
                [
                    binary,
                    "--config",
                    config,
                    "native",
                    "verify-promotion",
                    "--receipts",
                    receipts,
                    "--database",
                    name,
                    "--owner",
                    selected,
                ],
                capture_output=True,
                timeout=15,
            )
            assert (run.returncode == 0) == ok, (label, run.returncode)
            results.append(label)

        record("final-fixture", oid)
        verify("matching database and frozen files", True)
        verify("wrong owner", False, "another-owner")
        files.write_text("0" * 64 + "  b-final-cutover.json\n")
        verify("different file snapshot", False)
        files.write_text(digest + "  b-final-cutover.json\n")
        record("final-fixture", oid + 1)
        verify("same database name with different OID", False)
        record("final-fixture", oid)
        record("final-ambiguous", oid)
        verify("ambiguous final promotion", False)
        (receipts / "a-postgres-swap-intent-final-ambiguous.json").unlink()
        config.write_text(
            "[webui]\nDATABASE_URL="
            + json.dumps(dsn + "&" + urlencode({"options": "-c default_transaction_read_only=on"}))
            + "\n"
        )
        verify("read-only connection", False)
    print(f"{len(results)} promotion CLI contracts passed against disposable PostgreSQL.")


if __name__ == "__main__":
    main()
