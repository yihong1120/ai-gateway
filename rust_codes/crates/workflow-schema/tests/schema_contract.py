"""Compare the Rust and Python schemas, plus transactions upgrading legacy rows."""

from tempfile import TemporaryDirectory
from cryptography.fernet import Fernet
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import re
import difflib
import textwrap
import subprocess
import sys
import psycopg
from psycopg import sql

ROOT = Path(__file__).resolve().parents[4]
sys.path[:0] = [str(ROOT), str(ROOT / "rust_codes/tests")]
from postgres_fixture import postgres
from company_agent.runtime import migrations as agent
from examples.official_document_workflow.infrastructure.storage.migrations import (
    migrate as eip,
)

CLI = ROOT / "rust_codes/target/debug/workflow-schema"


def native(dsn, service, schema, action, extra=None):
    prefix = "COMPANY_AGENT" if service == "agent" else "EIP"
    env = {
        "PATH": os.environ["PATH"],
        prefix + "_DB_SCHEMA": schema,
        prefix + "_DATABASE_URL": dsn,
    }
    return subprocess.run(
        [CLI, service, action], env=env | (extra or {}), capture_output=True
    ).returncode


def tables(dsn, schema):
    pg = Path(subprocess.check_output(["pg_config", "--bindir"], text=True).strip())
    dump = subprocess.check_output(
        [
            pg / "pg_dump",
            "--schema-only",
            "--no-owner",
            "--no-privileges",
            "--no-comments",
            "-n",
            schema,
            dsn,
        ],
        text=True,
    )
    # pg_dump preserves indentation inside PL/pgSQL function body literals.
    dump = re.sub(
        r"(AS \$\$\n)(.*?)(\$\$;)",
        lambda m: m[1] + textwrap.dedent(m[2]) + m[3],
        dump,
        flags=re.S,
    )
    return "\n".join(
        line.replace(schema, "verified_schema")
        for line in dump.splitlines()
        if line.strip() and not line.startswith(("\\", "--"))
    )


def scenario(dsn):
    for service, reference, prefix in [
        ("agent", agent.migrate, "company_agent"),
        ("eip", eip, "eip"),
    ]:
        a = prefix + "_oracle"
        b = prefix + "_native"
        reference(dsn, a)
        assert native(dsn, service, b, "check") != 0
        with ThreadPoolExecutor(max_workers=3) as ex:
            assert (
                list(ex.map(lambda _: native(dsn, service, b, "upgrade"), range(3)))
                == [0] * 3
            )
        assert native(dsn, service, b, "check") == 0
        left, right = tables(dsn, a), tables(dsn, b)
        assert left == right, "\n".join(
            difflib.unified_diff(left.splitlines(), right.splitlines())
        )[:3000]
        with psycopg.connect(dsn) as db:
            db.execute(
                sql.SQL("INSERT INTO {}.schema_migrations(version) VALUES(100)").format(
                    sql.Identifier(b)
                )
            )
        assert native(dsn, service, b, "upgrade") != 0
    with psycopg.connect(dsn) as db:
        db.execute("CREATE SCHEMA company_agent_legacy")
        db.execute("SET LOCAL search_path TO company_agent_legacy")
        db.execute(
            "CREATE TABLE schema_migrations(version integer primary key,applied_at timestamptz not null default current_timestamp)"
        )
        for number, step in enumerate(
            [
                agent._initial,
                agent._chat_outbox,
                agent._delivery_retries,
                agent._job_failures,
            ],
            1,
        ):
            step(db)
            db.execute("INSERT INTO schema_migrations(version) VALUES(%s)", (number,))
        db.execute(
            "INSERT INTO nas_bindings VALUES('owner','hash',%s,'old-revision',42,true)",
            (b"opaque fixture",),
        )
        db.execute("CREATE SCHEMA eip_legacy")
        db.execute("SET LOCAL search_path TO eip_legacy")
        db.execute(
            """CREATE TABLE accounts(owner text PRIMARY KEY,identity text UNIQUE NOT NULL,secret bytea,generation text NOT NULL,enabled integer NOT NULL,next_run double precision NOT NULL,last_run double precision,message text NOT NULL DEFAULT '',failures integer DEFAULT 0 NOT NULL)"""
        )
        db.execute(
            "INSERT INTO accounts(owner,identity,secret,generation,enabled,next_run) VALUES('owner','identity',%s,'old-generation',1,0)",
            (b"opaque fixture",),
        )
    assert native(dsn, "agent", "company_agent_legacy", "upgrade") == 0
    assert native(dsn, "eip", "eip_legacy", "upgrade") == 0
    with psycopg.connect(dsn) as db:
        assert db.execute(
            "SELECT binding_id,revision,ciphertext FROM company_agent_legacy.nas_bindings"
        ).fetchone() == ("old-revision", "old-revision", b"opaque fixture")
        assert db.execute(
            "SELECT enabled,generation,secret FROM eip_legacy.accounts"
        ).fetchone() == (True, "old-generation", b"opaque fixture")
        db.execute("CREATE SCHEMA eip_broken")
        db.execute("CREATE TABLE eip_broken.accounts(owner text)")
    assert native(dsn, "eip", "eip_broken", "upgrade") != 0
    with TemporaryDirectory(prefix="schema-keys-") as path:
        base = Path(path)
        eip_key = base / "eip-state" / "key"
        settings = {
            "DATA_DIR": str(base / "webui"),
            "EIP_AUTOMATION_KEY_FILE": str(eip_key),
        }
        nas = base / "webui/company_agent/nas.key"
        checkpoint = nas.with_name("checkpoint.key")
        for service, prefix, keys in [
            ("eip", "eip", [eip_key]),
            ("agent", "company_agent", [checkpoint, nas]),
        ]:
            schema = prefix + "_keys"
            assert native(dsn, service, schema, "upgrade") == 0
            with ThreadPoolExecutor(max_workers=4) as ex:
                assert (
                    list(
                        ex.map(
                            lambda _: native(
                                dsn, service, schema, "init-keys", settings
                            ),
                            range(4),
                        )
                    )
                    == [0] * 4
                )
            values = [k.read_bytes() for k in keys]
            assert native(dsn, service, schema, "init-keys", settings) == 0
            assert all(
                k.stat().st_mode & 0o777 == 0o600 and k.read_bytes() == v
                for k, v in zip(keys, values)
            )
        assert (
            len({checkpoint.read_bytes(), nas.read_bytes()}) == 2
            and len(nas.read_bytes()) == len(checkpoint.read_bytes()) == 32
        )
        cipher = Fernet(eip_key.read_bytes())
        assert cipher.decrypt(cipher.encrypt(b"fixture")) == b"fixture"
        for service, schema, key in [
            ("eip", "eip_legacy", eip_key),
            ("agent", "company_agent_legacy", nas),
        ]:
            backup = key.with_name(key.name + ".saved")
            key.rename(backup)
            assert (
                native(dsn, service, schema, "init-keys", settings) != 0
                and not key.exists()
            )
            key.symlink_to(backup)
            assert native(dsn, service, schema, "init-keys", settings) != 0
            key.unlink()
            backup.rename(key)
            assert native(dsn, service, schema, "init-keys", settings) == 0
    with psycopg.connect(dsn) as db:
        assert db.execute(
            "SELECT to_regclass('eip_broken.schema_migrations') IS NULL"
        ).fetchone() == (True,)
    print(
        "Native Agent v6 / EIP v12 schemas match the Python PostgreSQL dumps. Legacy rows, concurrent upgrades, future versions and transaction rollback passed."
    )


if __name__ == "__main__":
    with postgres() as db:
        scenario(db)
