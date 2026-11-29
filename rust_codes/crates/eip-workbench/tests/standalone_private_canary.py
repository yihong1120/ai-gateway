"""Run the operator's private calendar check through a disposable named, saved account."""

import json
from pathlib import Path
import subprocess
from uuid import UUID

import pymupdf


def check(binary, db, env, owner, nc, observed):
    generation = db.execute(
        "SELECT generation FROM eip_native_fixture.accounts WHERE owner=%s", (owner,)
    ).fetchone()[0]
    identifier = UUID("a54c820c-7cdb-4e0d-a4b0-d8ba9da39d37")
    marker = "RUST-CALENDAR-" + identifier.hex[:8]
    day = "2027-12-15"
    nc.calendar_action = "Inspect " + marker
    nc.calendar_date = day
    nc.document_project = None
    source = Path(env["HOME"]) / "private" / "operator-test.pdf"
    with pymupdf.open() as pdf:
        page = pdf.new_page()
        for i, line in enumerate(
            (
                "2026-08-13",
                "WORK-178",
                "Delivery instructions for project Alpha",
                f"{nc.calendar_action} on {day}.",
            )
        ):
            page.insert_text((20, 50 + i * 20), line)
        pdf.save(source)
    source.chmod(0o600)
    command = [binary, "--ignored", "--exact", "standalone_http_entry", "--nocapture"]

    def call(account, **changes):
        candidate = dict(
            env,
            WORKBENCH_FIXTURE_CANARY_DAY=day,
            EIP_CANARY_OWNER=owner,
            EIP_CANARY_GENERATION=generation,
            EIP_CANARY_ACCOUNT=account,
            EIP_CANARY_ID=str(identifier),
            EIP_CANARY_SOURCE_PDF=str(source),
        )
        candidate.update(changes)
        return subprocess.run(
            command, capture_output=True, text=True, env=candidate, timeout=30
        )

    before = len(nc.created)
    logins = len(nc.logins)
    billing = len(observed)
    wrong = call("second")
    assert wrong.returncode and len(nc.created) == before
    assert len(nc.logins) == logins and len(observed) == billing
    attachments, projects, deletions = (
        len(nc.uploads),
        nc.sharing.copy(),
        list(nc.delete_requests),
    )
    for expected in (1, 0):
        result = call("first")
        assert result.returncode == 0, (result.stdout, result.stderr)
        report = next(
            json.loads(line)
            for line in result.stdout.splitlines()
            if line.startswith("{")
        )
        assert report == {
            "created": expected,
            "skipped": 1 - expected,
            "private": True,
            "readback_verified": True,
            "marker": marker,
        }
        assert len(nc.created) == before + 1 and len(observed) == billing + 2
        assert (
            observed[billing:]
            == [{"ai_usage_source": "official_document", "ai_usage_subject": "alice"}]
            * 2
        )
    assert (len(nc.uploads), nc.sharing, nc.delete_requests) == (
        attachments,
        projects,
        deletions,
    )
    event_id = f"2026-11-28 12:00:00;{len(nc.created)}"
    assert event_id in nc.detail_reads and event_id not in nc.attached
    assert nc.created[-1][14] == "1" and nc.created[-1][-3:] == ["Ru100", "", "Ru100"]
    assert nc.created[-1][1] == day and marker in nc.created[-1][0]
    changed = call("first", WORKBENCH_FIXTURE_CANARY_DAY="2027-12-16")
    assert (
        changed.returncode
        and len(nc.created) == before + 1
        and len(observed) == billing + 2
    )
    nc.allowed_deletes.add(event_id)
    retired = call("first", WORKBENCH_FIXTURE_RETIRE_CANARY="1")
    assert retired.returncode == 0 and nc.delete_requests == deletions + [event_id]
    assert event_id in nc.deleted and len(observed) == billing + 2
    print(
        "Named-account PDF canary verified paid analysis and review, private create, "
        "verified replay, mismatched binding and changed request scope.",
        flush=True,
    )
