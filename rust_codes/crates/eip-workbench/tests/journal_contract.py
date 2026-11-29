"""Cross-language calendar receipt aliases on real PostgreSQL, including concurrent claims."""

from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import os
import sys

HERE = Path(__file__).resolve()
sys.path[:0] = [
    str(HERE.parents[4]),
    str(HERE.parents[1] / "host"),
    str(HERE.parents[3] / "tests"),
]
from postgres_fixture import postgres
from examples.official_document_workflow.infrastructure.storage import state
from native_journal import install


def exercise(dsn):
    schema = "eip_journal_contract"
    python = state.Journal(dsn=dsn, schema=schema)
    install(
        Path(os.environ.get("RUST_EIP_BIN_DIR", HERE.parents[3] / "target/debug"))
        / "libdocument_workflow.so"
    )
    native = state.Journal(dsn=dsn, schema=schema)
    assert native._native_calendar_journal
    keys = ["canonical", "line-with-newline", "source-signature"]
    with ThreadPoolExecutor(max_workers=6) as workers:
        outcomes = list(
            workers.map(lambda _: native.reserve_event(keys[0], keys[1:]), range(6))
        )
    assert outcomes.count("reserved") == 1 and outcomes.count("unknown") == 5
    assert python.statuses(keys) == {k: "unknown" for k in keys}
    python.done(
        keys[0], aliases=keys[1:], receipt={"event_id": "42", "detail_verified": True}
    )
    assert native.reserve_event("new-source-alias", keys) == "done"
    assert native.status("new-source-alias") == "done"
    assert python.reserve("unverified")
    assert (
        native.reserve_event("already_done", ["new-source-alias", "unverified"])
        == "unknown"
    )
    assert native.reserve("fresh") and not python.reserve("fresh")
    native.done(
        "fresh",
        aliases=["fresh"],
        receipt={"event_id": "forged", "detail_verified": False},
    )
    with python.connect() as db:
        assert db.execute(
            "SELECT count(*) FROM event_receipts WHERE key='fresh'"
        ).fetchone() == (0,)
    native.done("fresh", receipt={"event_id": "12", "detail_verified": True})
    with python.connect() as db:
        assert db.execute(
            "SELECT event_id FROM event_receipts WHERE key='fresh'"
        ).fetchone() == ("12",)
    native.reserve_source_batch("batch", "manifest")
    python.reserve_source_batch("batch", "manifest")
    assert (
        native.source_manifest("batch") == python.source_manifest("batch") == "manifest"
    )
    for actor in [native, python]:
        try:
            actor.reserve_source_batch("batch", "changed")
        except ValueError:
            pass
        else:
            raise AssertionError("changed manifest accepted")
    print(
        "Native calendar PG journal passed concurrent reserve, unknown/done aliases across runtimes, verified receipts and source-batch mismatch."
    )


if __name__ == "__main__":
    with postgres() as dsn:
        exercise(dsn)
