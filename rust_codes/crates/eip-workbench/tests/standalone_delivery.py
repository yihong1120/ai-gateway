"""Exercise unattended delivery through the normal scheduler and stock file API."""

from io import BytesIO
import time
from zipfile import ZipFile


def check(
    env,
    db,
    nc,
    users,
    get,
    post,
    start,
    stop,
    workbench,
    c,
    raw,
    auth,
    signin,
    observed,
    redis,
):
    owner = users["alice"][0]
    nc.extra_flow = nc.load_test = False
    nc.flow_id = "121"
    db.execute(
        "INSERT INTO access_grant(id,resource_type,resource_id,principal_type,principal_id,permission,created_at) VALUES('delivery-grant','model','official_document_processor','user',%s,'read',1)",
        (owner,),
    )
    body = dict(
        account="first",
        password="synthetic-password",
        accept_http=True,
        save_credentials=True,
        enable_auto=True,
    )
    assert post("link", body).is_success
    stop(workbench)
    from open_webui.utils.auth import decode_token

    claims = decode_token(users["alice"][1])
    revocation = "open-webui:auth:token:" + claims["jti"] + ":revoked"
    assert not redis.exists(revocation)
    assert c.post(raw + "/api/v1/auths/signout", headers=auth("alice")).is_success
    assert redis.get(revocation) == b"1" and redis.ttl(revocation) > 0
    del users["alice"]
    c.cookies.clear()
    assert c.get(raw + "/api/v1/auths/").status_code in (401, 403)
    # A distinct source hash requires a fresh, owner-attributed model response.
    import pymupdf

    with pymupdf.open(stream=nc.pdf, filetype="pdf") as pdf:
        pdf.set_metadata({"title": "Unattended synthetic delivery"})
        nc.pdf = pdf.tobytes()
    delivered_pdf = nc.pdf
    baseline = len(observed)
    env["EIP_STANDALONE_DISCOVERY"] = "false"
    env["EIP_STANDALONE_DELIVERY"] = "true"

    def cycle(success):
        db.execute(
            "UPDATE eip_native_fixture.accounts SET next_run=0 WHERE owner=%s", (owner,)
        )
        proc = start()
        deadline = time.monotonic() + 40
        while True:
            scheduler = get("health", "admin").json()["workers"]["scheduler"]
            assert scheduler["mode"] == "document_delivery"
            if scheduler["successes"] + scheduler["failures"]:
                break
            assert time.monotonic() < deadline, scheduler
            time.sleep(0.2)
        if success is not None:
            assert scheduler["successes"] == int(success), scheduler
        return proc

    def outputs():
        return db.execute(
            "SELECT r.id,r.kind,r.state FROM eip_native_fixture.clarification_outputs r JOIN eip_native_fixture.tasks t ON r.owner=t.owner AND r.job_id=t.id WHERE t.owner=%s AND t.document_id='121' ORDER BY r.kind",
            (owner,),
        ).fetchall()

    workbench = cycle(True)
    rows = outputs()
    assert [r[1:] for r in rows] == [
        ("document_docx", "stored"),
        ("document_pdf", "stored"),
        ("eip_source", "stored"),
    ], rows
    assert db.execute(
        "SELECT phase FROM eip_native_fixture.tasks WHERE owner=%s AND document_id='121'",
        (owner,),
    ).fetchone() == ("done",)
    assert observed[baseline:] == [
        {"ai_usage_source": "official_document", "ai_usage_subject": "alice"}
    ] * 2
    stop(workbench)
    workbench = cycle(True)
    assert outputs() == rows and len(observed) == baseline + 2
    users["alice"] = signin("alice")
    result = next(
        r for r in get("status").json()["automatic_results"] if r["phase"] == "done"
    )
    assert len(result["files"]) == 2
    for output in result["files"]:
        response = c.get(raw + output["url"], headers=auth("alice"))
        assert response.is_success
        if output["kind"] == "document_pdf":
            assert response.content == nc.pdf
        else:
            assert "word/document.xml" in ZipFile(BytesIO(response.content)).namelist()
        assert c.get(raw + output["url"], headers=auth("bob")).status_code == 404
    stop(workbench)
    nc.flow_id = "122"
    # Terminate the worker after an attributed model request, before its response.
    import threading

    with pymupdf.open(stream=nc.pdf, filetype="pdf") as pdf:
        pdf.set_metadata({"title": "Interrupted test"})
        nc.pdf = pdf.tobytes()
    nc.model_gate = (threading.Event(), threading.Event())
    db.execute(
        "UPDATE eip_native_fixture.accounts SET next_run=0 WHERE owner=%s", (owner,)
    )
    workbench = start()
    try:
        assert nc.model_gate[0].wait(15)
        workbench.kill()
        workbench.wait(15)
    finally:
        nc.model_gate[1].set()
    calls_after_interrupt = len(observed)
    assert calls_after_interrupt == baseline + 3
    workbench = cycle(True)
    assert db.execute(
        "SELECT phase FROM eip_native_fixture.tasks WHERE owner=%s AND document_id='122'",
        (owner,),
    ).fetchone() == ("needs_review",)
    assert len(observed) == calls_after_interrupt
    stop(workbench)
    nc.model_gate = None
    nc.flow_id = "123"
    db.execute("DELETE FROM access_grant WHERE id='delivery-grant'")
    workbench = cycle(False)
    denied = db.execute(
        "SELECT id,phase FROM eip_native_fixture.tasks WHERE owner=%s AND document_id='123'",
        (owner,),
    ).fetchone()
    assert denied[1] == "needs_review" and len(observed) == calls_after_interrupt
    assert not db.execute(
        "SELECT id FROM eip_native_fixture.clarification_outputs WHERE job_id=%s",
        (denied[0],),
    ).fetchall()
    stop(workbench)
    # A legacy discovered record containing prior outputs must retain them.
    nc.flow_id = "121"
    db.execute(
        "UPDATE eip_native_fixture.tasks SET phase='discovered' WHERE owner=%s AND document_id='121'",
        (owner,),
    )
    workbench = cycle(True)
    recovered = db.execute(
        "SELECT phase FROM eip_native_fixture.tasks WHERE owner=%s AND document_id='121'",
        (owner,),
    ).fetchone()
    assert recovered == ("needs_review",) and outputs() == rows
    assert len(observed) == calls_after_interrupt
    stop(workbench)
    db.execute(
        "INSERT INTO access_grant(id,resource_type,resource_id,principal_type,principal_id,permission,created_at) VALUES('delivery-grant','model','official_document_processor','user',%s,'read',1)",
        (owner,),
    )
    nc.flow_id = "125"
    nc.no_attachment = True
    for phase in ("no_pdf", "no_pdf_final"):
        workbench = cycle(True)
        assert db.execute(
            "SELECT phase FROM eip_native_fixture.tasks WHERE owner=%s AND document_id='125'",
            (owner,),
        ).fetchone() == (phase,)
        stop(workbench)
        db.execute(
            "UPDATE eip_native_fixture.tasks SET updated=updated-3601 WHERE owner=%s AND document_id='125'",
            (owner,),
        )
    nc.no_attachment = False
    assert len(observed) == calls_after_interrupt
    # All seven opt-ins become due together. Block the first four downloads so
    # the account limit is observable even on a fast machine.
    batch = [users[name][0] for name in users if name.startswith("scan")]
    assert len(batch) == 7
    for user_id in batch:
        db.execute(
            "INSERT INTO access_grant(id,resource_type,resource_id,principal_type,principal_id,permission,created_at) VALUES(%s,'model','official_document_processor','user',%s,'read',1)",
            ("delivery-" + user_id, user_id),
        )
    nc.pdf = delivered_pdf
    nc.flow_id = "124"
    nc.downloading = []
    nc.download_barrier = (threading.Event(), threading.Event())
    db.execute(
        "UPDATE eip_native_fixture.accounts SET next_run=0 WHERE owner=ANY(%s)",
        (batch,),
    )
    workbench = start()
    try:
        assert nc.download_barrier[0].wait(20)
        assert len(set(nc.downloading)) == 4
        assert (
            get("health", "admin").json()["workers"]["scheduler"]["active_accounts"]
            == 4
        )
    finally:
        nc.download_barrier[1].set()
    deadline = time.monotonic() + 30
    while True:
        health = get("health", "admin").json()["workers"]["scheduler"]
        if health["successes"] + health["failures"] == 7:
            break
        assert time.monotonic() < deadline, health
        time.sleep(0.2)
    assert health["successes"] == 7 and len(set(nc.downloading)) == 7
    rows = db.execute(
        "SELECT t.owner, t.phase, count(r.id) FROM eip_native_fixture.tasks t LEFT JOIN eip_native_fixture.clarification_outputs r ON t.id=r.job_id AND r.owner=t.owner AND r.state='stored' WHERE t.document_id='124' GROUP BY t.owner,t.phase"
    ).fetchall()
    assert set(rows) == {(u, "done", 3) for u in batch}, rows
    print(
        "Seven owners received seven documents with four concurrent downloads and 21 verified file receipts.",
        flush=True,
    )
    print(
        "Persistent sign-out, unattended delivery, attributed billing, file readback, restart after interrupted billing and grant revocation passed.",
        flush=True,
    )
    from standalone_calendar_delivery import check as check_calendar_delivery

    check_calendar_delivery(nc, db, owner, cycle, start, stop, workbench, c, raw, auth, signin, users, get, delivered_pdf, observed)
    from standalone_output_repair import check as check_output_repair

    check_output_repair(db, env, owner, get)
    print("Signed-out file repair verified stored and deleted receipts, blocked ambiguous files, "
          "owner-scoped publication and chat revision changes.", flush=True)
