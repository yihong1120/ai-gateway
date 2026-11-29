"""Exercise scheduled cleanup of real fixture imports against independently owned manual entries."""

import base64
import hashlib
import json
import os
from pathlib import Path

from cryptography.fernet import Fernet


def check(nc, db, cycle, stop, workbench, ready, narrower, ambiguous):
    stop(workbench)
    schema = "eip_native_fixture.calendar_managed_events"
    retained = {}

    def human(original_id, members):
        original = nc.created[int(original_id.split(";")[1]) - 1]
        nc.created.append(original.copy())
        number = len(nc.created)
        human_id = f"2026-11-29 13:40:01;{number}"
        nc.event_ids[number] = human_id
        nc.event_owners[human_id] = "807"
        nc.sharing[human_id] = ("72", members)
        retained[original_id] = human_id

    human(ready, {"Ru100", "Ru200", "Ru807"})
    human(narrower, {"Ru100", "Ru807"})
    human(ambiguous, {"Ru100", "Ru200", "Ru807"})
    nc.allowed_deletes.update((ready, ambiguous))
    # The server acknowledges the second delete, but still returns the old record.
    nc.unconfirmed_deletes.add(ambiguous)
    nc.corrupt_attachment = False

    def record(event_id):
        return db.execute(
            f"SELECT state,backup FROM {schema} WHERE identity='100' AND event_id=%s",
            (event_id,),
        ).fetchone()

    def due(event_id):
        assert record(event_id)[0] == "ready", record(event_id)[0]
        db.execute(
            f"UPDATE {schema} SET next_check=0 WHERE identity='100' AND event_id=%s",
            (event_id,),
        )

    # Check the two certain cases before injecting the indeterminate remote result.
    db.execute(
        f"UPDATE {schema} SET next_check=9999999999 WHERE identity='100' AND state='ready'"
    )
    due(ready)
    due(narrower)
    workbench = cycle(None)
    status = {key: record(key)[0] for key in (ready, narrower)}
    assert status == {ready: "deleted", narrower: "review"}, (
        status,
        nc.delete_requests,
        nc.detail_reads[-16:],
        db.execute(
            f"SELECT event_id,state,next_check FROM {schema} WHERE event_id=ANY(%s)",
            ([ready, narrower],),
        ).fetchall(),
    )
    assert nc.delete_requests == [ready] and nc.deleted == {ready}
    assert narrower in nc.sharing and nc.sharing[retained[narrower]][1] == {
        "Ru100",
        "Ru807",
    }
    assert record(narrower)[1] is None
    encrypted = bytes(record(ready)[1])
    decrypt = Fernet(Path(os.environ["EIP_AUTOMATION_KEY_FILE"]).read_bytes()).decrypt
    decoded = json.loads(decrypt(encrypted))
    assert decoded["owner"] == f"calendar-managed:100:{ready}"
    backup = decoded["value"]
    assert backup["contract"] == "manual-supersession-v1"
    assert (
        backup["removed"][0][0] == ready and backup["retained"][0][0] == retained[ready]
    )
    attachment = nc.uploads[nc.attached[ready][0][1]]
    assert backup["files"] == [
        {
            "name": attachment["filename"],
            "sha256": hashlib.sha256(attachment["body"]).hexdigest(),
            "data_base64": base64.b64encode(attachment["body"]).decode(),
        }
    ]
    stop(workbench)
    due(ambiguous)
    workbench = cycle(None)
    assert nc.delete_requests == [ready, ambiguous] and nc.deleted == {ready}
    assert record(ambiguous)[0] in {"review", "deleting"} and record(ambiguous)[1]
    stop(workbench)
    workbench = cycle(None)
    assert nc.delete_requests == [ready, ambiguous] and nc.deleted == {ready}
    assert nc.sharing[retained[ready]] == ("72", {"Ru100", "Ru200", "Ru807"})
    print(
        "Managed cleanup verified encrypted attachment backup, narrower-audience refusal, "
        "retained manual event and readback failure without a repeated delete.",
        flush=True,
    )
