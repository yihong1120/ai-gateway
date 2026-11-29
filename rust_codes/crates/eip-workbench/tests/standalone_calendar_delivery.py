"""Private Netask and model fixtures for the signed-out calendar delivery contract."""

import json
from threading import Event

import pymupdf


def calendar_response(netask, request, analysis):
    text = request["input"][1]["content"][0]["text"]
    message = json.loads(text.split("\n", 1)[1].rsplit("\n", 1)[0])
    if request["input"][0]["content"][0]["text"].startswith("你是行事曆重複核對者"):
        assert request["max_output_tokens"] == 4000
        checks = []
        for event in message["events"]:
            assert event["candidates"]
            checks.append(
                {
                    "index": event["index"],
                    "candidates": [
                        {
                            "candidate_index": candidate["candidate_index"],
                            "relation": "uncertain",
                            "reason": "The existing record lacks enough information to distinguish the work.",
                            "incoming_quote": event["incoming"]["title"],
                            "existing_quote": candidate["event"]["title"],
                            "identity_evidence": [],
                            "difference_evidence": [],
                        }
                        for candidate in event["candidates"]
                    ],
                }
            )
        netask.reconciliations += 1
        return {"checks": checks}
    if "events" in message:
        events = message["events"]
        assert len(events) == 1
        netask.reviews += 1
        return {
            "checks": [
                {
                    "index": 0,
                    "decision": "keep",
                    "target": None,
                    "reason": "Explicit action and date in attachment",
                    "evidence_spans": events[0]["evidence_spans"]["action"],
                }
            ],
            "issues": [],
        }
    action = netask.calendar_action
    idx = next(
        i
        for i, line in message["sources"][0]["lines"]
        if action + " on " + netask.calendar_date in line
    )
    span = [{"source_id": "S1", "start_line": idx, "end_line": idx}]
    evidence = {
        key: span
        if key in {"title", "action", "start_date", "end_date", "relevance"}
        else []
        for key in (
            "title",
            "action",
            "project_name",
            "location",
            "responsible_party",
            "relevance",
            "start_date",
            "start_time",
            "end_date",
            "end_time",
            "anchor_date",
        )
    }
    event = dict.fromkeys(
        ["project_name", "location", "responsible_party", "start_time", "end_time"]
    )
    event.update(
        status="current",
        kind="task",
        action=action,
        title=action,
        assignment={"executor": None, "date_basis": "explicit", "anchor_date": None},
        tentative_schedule=None,
        start_date=netask.calendar_date,
        end_date=netask.calendar_date,
        evidence_spans=evidence,
        description_spans=span,
    )
    if project := getattr(netask, "document_project", None):
        project_line = next(
            i for i, line in message["sources"][0]["lines"] if project in line
        )
        proof = {
            "source_id": "S1",
            "start_line": project_line,
            "end_line": project_line,
        }
        event["project_name"] = project
        event["evidence_spans"]["project_name"] = [proof]
        event["description_spans"] = sorted(
            [*span, proof], key=lambda r: r["start_line"]
        )
    analysis["events"] = [event]
    return analysis


def check(
    nc,
    db,
    owner,
    cycle,
    start,
    stop,
    workbench,
    c,
    raw,
    auth,
    signin,
    users,
    get,
    pdf_bytes,
    observed,
):
    stop(workbench)
    nc.download_barrier = None
    nc.reviews = 0
    nc.reconciliations = 0

    def setup(flow, action, day, project=None):
        nc.flow_id = flow
        nc.calendar_date = day
        nc.calendar_action = action
        nc.document_project = project
        with pymupdf.open(stream=pdf_bytes, filetype="pdf") as pdf:
            pdf[0].insert_text((20, 200), f"{action} on {day}.")
            if project:
                pdf[0].insert_text((20, 225), "Project: " + project)
            nc.pdf = pdf.tobytes()

    def state():
        return db.execute(
            "SELECT id,phase FROM eip_native_fixture.tasks WHERE owner=%s AND document_id=%s",
            (owner, nc.flow_id),
        ).fetchone()

    db.execute(
        "UPDATE eip_native_fixture.accounts SET calendar_attach_renamed_pdf=true WHERE owner=%s",
        (owner,),
    )
    setup("126", "Stock inspection", "2026-12-22")
    assert c.post(raw + "/api/v1/auths/signout", headers=auth("alice")).is_success
    del users["alice"]
    c.cookies.clear()
    before = len(nc.created)
    calls = len(observed)
    workbench = cycle(None)
    task, phase = state()
    users["alice"] = signin("alice")
    item = next(r for r in get("status").json()["automatic_results"] if r["id"] == task)
    assert phase == "done", (
        phase,
        item["notice"],
        item["errors"],
        nc.reviews,
        len(nc.created),
        len(nc.uploads),
    )
    assert nc.reviews == 1 and len(nc.created) == before + 1
    assert (
        observed[calls:]
        == [{"ai_usage_source": "official_document", "ai_usage_subject": "alice"}] * 2
    )
    event_id = f"2026-11-28 12:00:00;{len(nc.created)}"
    assert event_id in nc.detail_reads
    assert nc.created[-1][1] == nc.calendar_date and nc.created[-1][14] == "1"
    users["alice"] = signin("alice")
    item = next(r for r in get("status").json()["automatic_results"] if r["id"] == task)
    assert item["calendar_sync"]["created"] == 1 and not item["calendar_pending"], item
    assert {"document_pdf", "document_docx", "calendar_csv"} <= {
        f["kind"] for f in item["files"]
    }
    assert event_id in nc.attachment_reads and len(nc.uploads) == 1
    attachment_id = nc.attached[event_id][0][1]
    saved = nc.uploads[attachment_id]
    output = next(f for f in item["files"] if f["kind"] == "document_pdf")
    downloaded = c.get(raw + output["url"], headers=auth("alice"))
    assert downloaded.is_success and downloaded.content == nc.pdf == saved["body"]
    assert output["name"] == saved["filename"]
    stop(workbench)
    calls = len(observed)
    workbench = cycle(True)
    assert (
        len(nc.created) == before + 1
        and len(observed) == calls
        and len(nc.uploads) == 1
    )
    stop(workbench)

    # A fresh inbox task can refer to the same already-imported source.
    nc.flow_id = "130"
    workbench = cycle(None)
    repeated = next(
        r for r in get("status").json()["automatic_results"] if r["id"] == state()[0]
    )
    assert repeated["phase"] == "done" and repeated["calendar_sync"]["skipped"] == 1, (
        repeated["notice"]
    )
    assert (
        repeated["calendar_sync"]["created"] == 0
        and len(nc.uploads) == 1
        and len(nc.created) == before + 1
    )
    stop(workbench)

    # Match a real account-visible project to an exact project name in this independent document.
    db.execute(
        "UPDATE eip_native_fixture.accounts SET calendar_attach_renamed_pdf=false WHERE owner=%s",
        (owner,),
    )
    setup("128", "Inspect concrete", "2027-02-08", "River Crossing")
    workbench = cycle(None)
    row = next(
        r for r in get("status").json()["automatic_results"] if r["id"] == state()[0]
    )
    assert state()[1] == "done" and len(nc.created) == before + 2, row["notice"]
    shared_id = f"2026-11-28 12:00:00;{len(nc.created)}"
    assert nc.sharing == {shared_id: ("72", {"Ru100", "Ru200"})}
    assert shared_id in nc.sharing_reads and len(nc.uploads) == 1
    stop(workbench)

    # Kill the process after the remote Update committed, before its HTTP reply.
    setup("127", "Ship materials", "2027-03-15")
    nc.calendar_write_gate = (Event(), Event())
    db.execute(
        "UPDATE eip_native_fixture.accounts SET next_run=0 WHERE owner=%s", (owner,)
    )
    workbench = start()
    try:
        assert nc.calendar_write_gate[0].wait(20), state()
        workbench.kill()
        workbench.wait(15)
    finally:
        nc.calendar_write_gate[1].set()
    nc.calendar_write_gate = None
    calls = len(observed)
    workbench = cycle(True)
    assert len(nc.created) == before + 3 and len(observed) == calls
    assert state()[1] == "needs_review" and len(nc.uploads) == 1
    stop(workbench)

    # A positive upload response and matching metadata cannot substitute for a byte readback.
    db.execute(
        "UPDATE eip_native_fixture.accounts SET calendar_attach_renamed_pdf=true WHERE owner=%s",
        (owner,),
    )
    setup("129", "Verify bolts", "2027-04-19")
    nc.corrupt_attachment = True
    workbench = cycle(False)
    assert state()[1] == "needs_review"
    assert len(nc.created) == before + 4 and len(nc.uploads) == 2
    stop(workbench)
    nc.corrupt_attachment = False
    calls = len(observed)
    workbench = cycle(True)
    assert state()[1] == "needs_review" and len(observed) == calls
    assert len(nc.created) == before + 4 and len(nc.uploads) == 2
    stop(workbench)

    # The earlier manual Stock test occupies this day. An explicitly uncertain
    # live-match review must keep both that entry and the write journal untouched.
    setup("131", "Stock inspection", "2026-11-28")
    calls = len(observed)
    workbench = cycle(False)
    assert state()[1] == "needs_review" and nc.reconciliations == 1
    assert len(nc.created) == before + 4 and len(nc.uploads) == 2
    assert (
        observed[calls:]
        == [{"ai_usage_source": "official_document", "ai_usage_subject": "alice"}] * 3
    )
    stop(workbench)
    calls = len(observed)
    workbench = cycle(True)
    assert state()[1] == "needs_review" and len(observed) == calls
    assert len(nc.created) == before + 4 and len(nc.uploads) == 2
    stop(workbench)

    # Bind a verified file to the shared project record and replay it with a new inbox task ID.
    setup("132", "Sample asphalt", "2027-06-07", "River Crossing")
    workbench = cycle(None)
    result = next(
        r for r in get("status").json()["automatic_results"] if r["id"] == state()[0]
    )
    assert result["phase"] == "done" and result["calendar_sync"]["created"] == 1, (
        result["notice"]
    )
    bound_id = f"2026-11-28 12:00:00;{len(nc.created)}"
    assert nc.sharing[bound_id] == ("72", {"Ru100", "Ru200"})
    assert bound_id in nc.sharing_reads and bound_id in nc.attachment_reads
    key = nc.attached[bound_id][0][1]
    assert nc.uploads[key]["body"] == nc.pdf
    stop(workbench)
    nc.flow_id = "133"
    workbench = cycle(None)
    replay = next(
        r for r in get("status").json()["automatic_results"] if r["id"] == state()[0]
    )
    assert replay["phase"] == "done" and replay["calendar_sync"]["skipped"] == 1, (
        replay["notice"]
    )
    assert replay["calendar_sync"]["created"] == 0
    assert len(nc.created) == before + 5 and len(nc.uploads) == 3
    assert (
        nc.sharing[bound_id] == ("72", {"Ru100", "Ru200"})
        and len(nc.attached[bound_id]) == 1
    )
    print(
        "Signed-out calendar delivery verified one private creation, source-grounded review, event readback, "
        "exact project membership, verified attachment bytes, ambiguous-write recovery, corrupt readback "
        "and an unresolved collision.",
        flush=True,
    )
    stop(workbench)
    setup("134", "Verify drill", "2027-08-15", "River Crossing")
    workbench = cycle(None)
    assert state()[1] == "done" and len(nc.created) == before + 6
    ambiguous_id = f"2026-11-28 12:00:00;{len(nc.created)}"
    from standalone_supersession import check as check_supersession

    check_supersession(
        nc, db, cycle, stop, workbench, bound_id, shared_id, ambiguous_id
    )
