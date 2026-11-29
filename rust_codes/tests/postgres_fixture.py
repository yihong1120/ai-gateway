"""A disposable PostgreSQL cluster reachable only through its private Unix socket."""

from contextlib import contextmanager
from pathlib import Path
from tempfile import TemporaryDirectory
import subprocess


@contextmanager
def postgres():
    binaries = Path(
        subprocess.check_output(["pg_config", "--bindir"], text=True).strip()
    )
    with TemporaryDirectory(prefix="native-contract-") as scratch:
        root = Path(scratch)
        sock = root / "socket"
        sock.mkdir()
        subprocess.run(
            [
                binaries / "initdb",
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
                binaries / "pg_ctl",
                "-D",
                root / "db",
                "-l",
                root / "postgres.log",
                "-o",
                f"-c listen_addresses='' -k {sock} -p 15432",
                "-w",
                "start",
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
        try:
            yield f"postgresql://fixture@localhost:15432/postgres?host={sock}"
        finally:
            subprocess.run(
                [binaries / "pg_ctl", "-D", root / "db", "-m", "immediate", "stop"],
                check=True,
                stdout=subprocess.DEVNULL,
            )
