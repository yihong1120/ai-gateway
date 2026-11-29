"""End-to-end operations with stock authenticated file storage and model grants."""

import ast
import csv
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import threading
import time
from zipfile import ZipFile

WS = Path(__file__).resolve().parents[3]


def calendar(client, raw, post, auth, netask, db, users):
    source = WS / "crates/document-workflow/tests/fixtures/calendar-input.csv"
    with source.open(encoding="utf-8-sig") as f:
        headers = next(csv.reader(f))
    buf = io.StringIO(newline="")
    writer = csv.DictWriter(buf, fieldnames=headers)
    writer.writeheader()
    writer.writerow(
        {
            "Subject": "Stock test",
            "Start Date": "2026/11/28",
            "End Date": "2026/11/28",
            "Description": "Synthetic",
            "All day event": "真",
        }
    )
    ret = client.post(
        raw + "/api/v1/files/?process=false",
        headers=auth("alice"),
        files={"file": ("calendar.csv", buf.getvalue().encode(), "text/csv")},
    )
    assert ret.is_success, ret.text
    key = ret.json()["id"]
    # Workflow-generated CSVs use the top-level server-maintained source group.
    original = client.post(
        raw + "/api/v1/files/?process=false",
        headers=auth("alice"),
        files={"file": ("original.txt", b"synthetic source", "text/plain")},
    ).json()["id"]
    db.execute(
        "UPDATE file SET meta=jsonb_set(meta::jsonb,'{eip_group_source_ids}',to_jsonb(%s::text[])) WHERE id=%s",
        ([original], key),
    )
    for who in ("admin", "bob"):
        assert post("preview", {"file_id": key}, who).status_code in (400, 422)
    preview = lambda: post("preview", {"file_id": key})
    initial = preview()
    assert initial.is_success, initial.text
    view = initial.json()
    assert view["events"][0]["status"] == "new" and view["account"] == "first"
    assert "prepared" not in view and not any(k in str(view) for k in ("Xu100", "/rpc2.php", "source_batch"))
    approve = {"token": view["token"], "confirm": True}
    assert post("confirm", approve, "bob").status_code == 400
    assert post("confirm", {**approve, "confirm": False}).status_code == 422
    assert not netask.created
    saved = post("confirm", approve)
    assert saved.json() == dict(created=1, skipped=0), (saved.status_code, saved.text)
    assert post("confirm", approve).json() == dict(created=0, skipped=1) and len(netask.created) == 1
    assert preview().json()["events"][0]["status"] == "done"
    count = db.execute("SELECT count(*) FROM eip_native_fixture.writes WHERE status='done'").fetchone()[0]
    assert count >= 2
    assert db.execute("SELECT count(*) FROM eip_native_fixture.source_manifests").fetchone() == (1,)
    # The server-held artifact pins both its owner and the EIP binding revision.
    import hashlib

    scope = "company_agent_standalone"
    db.execute(f"CREATE SCHEMA {scope}")
    db.execute(
        f"CREATE TABLE {scope}.artifacts(id text PRIMARY KEY,job text,owner text,name text,sha text,data bytea)"
    )
    db.execute(
        f"CREATE TABLE {scope}.eip_calendar_sources(owner text,job text,artifact text,revision text,csv_format text)"
    )
    db.execute(f"CREATE TABLE {scope}.audit(job text,owner text,action text,status text,at double precision)")
    sha = hashlib.sha256(buf.getvalue().encode()).hexdigest()
    owner = users["alice"][0]
    generation = db.execute(
        "SELECT generation FROM eip_native_fixture.accounts WHERE owner=%s", (owner,)
    ).fetchone()[0]
    db.execute(
        f"INSERT INTO {scope}.artifacts VALUES('csv','job',%s,'calendar.csv',%s,%s)",
        (owner, sha, buf.getvalue().encode()),
    )
    db.execute(f"INSERT INTO {scope}.eip_calendar_sources VALUES(%s,'job','csv',%s,'plain')", (owner, generation))

    def company(path, body, who="alice"):
        return client.post(
            "http://127.0.0.1:18093/agents/calendar/" + path,
            headers={**auth(who), "Origin": "https://workbench.test", "X-Company-Action": "1"},
            json=body,
        )

    assert company("preview", {"artifact_id": "csv"}, "bob").status_code == 422
    item = company("preview", {"artifact_id": "csv"})
    assert item.is_success, item.text
    assert item.json()["events"][0]["status"] == "done"
    token = dict(token=item.json()["token"], confirm=True)
    assert company("confirm", token).json() == dict(created=0, skipped=1)
    assert db.execute(f"SELECT count(*) FROM {scope}.audit").fetchone() == (1,)
    db.execute(f"UPDATE {scope}.artifacts SET sha='changed'")
    assert company("confirm", token).status_code == 422
    # The URL-decoded file includes its UTF-8 BOM. The 1 MiB limit is applied
    # after decoding, before any EIP staging or calendar mutation.
    db.execute(f"UPDATE {scope}.eip_calendar_sources SET csv_format='netask-urlencoded-v1'")
    for length, over_limit in ((1_048_573, False), (1_048_574, True)):
        payload = b"%20" * length
        db.execute(
            f"UPDATE {scope}.artifacts SET data=%s,sha=%s",
            (payload, hashlib.sha256(payload).hexdigest()),
        )
        rejected = company("preview", {"artifact_id": "csv"})
        assert rejected.status_code == 422, rejected.text
        assert ("1 MiB" in rejected.text) == over_limit, rejected.text
    db.execute("UPDATE file SET user_id=%s WHERE id=%s", (users["bob"][0], original))
    assert post("confirm", approve).status_code in (400, 422)
    db.execute("UPDATE file SET user_id=%s WHERE id=%s", (users["bob"][0], key))
    assert post("confirm", approve).status_code in (400, 422) and len(netask.created) == 1
    print(
        "Stock WebUI file ownership and native calendar staging, live match, private create/readback, journaled replay verified.",
        flush=True,
    )


def documents(client, raw, post, get, auth, netask, db, users, stack, handle):
    source = Path(os.environ.get(
        "EIP_FIXTURE_DOCUMENT_FUNCTION",
        WS.parent / "examples/openwebui/functions/official_document_processor_pipe.py",
    ))
    operator = users["admin"][0]
    db.execute(
        "INSERT INTO function(id,user_id,name,type,content,meta,valves,is_active,is_global,updated_at,created_at) VALUES('official_document_processor',%s,'document','pipe',%s,'{}','{}',true,false,1,1)",
        (operator, source.read_text()),
    )
    registered = client.post(
        raw + "/api/v1/models/create",
        headers=auth("admin"),
        json={
            "id": "official_document_processor",
            "name": "Synthetic document",
            "params": {},
            "meta": {},
            "base_model_id": None,
            "is_active": True,
            "access_grants": [],
        },
    )
    assert registered.is_success, registered.text
    submit = lambda text: post("process", {"handles": [handle], "instruction": text})
    assert submit("只輸出 Word").status_code == 403
    db.execute(
        "INSERT INTO access_grant(id,resource_type,resource_id,principal_type,principal_id,permission,created_at) VALUES('doc-grant','model','official_document_processor','user',%s,'read',1)",
        (users["alice"][0],),
    )
    observed = []
    active = threading.Event()
    release = threading.Event()
    planner_started = threading.Event()
    planner_release = threading.Event()
    planned = []
    natural = "麻煩替我把附件整理成可再編輯的文件即可，無需其他輸出。"
    calendar_instruction = "另外請替我排進行事曆"
    truncated = "請整理成可下載的附件，等回覆完整再輸出。"
    revoked = "請幫忙整理這筆公文的 Word 版本就好。"
    prompts = WS.parent / "examples/official_document_workflow/application/prompts.py"
    official_prompt = next(
        ast.literal_eval(stmt.value)
        for stmt in ast.parse(prompts.read_text()).body
        if isinstance(stmt, ast.Assign)
        and any(isinstance(k, ast.Name) and k.id == "INSTRUCTION_PLANNER_PROMPT" for k in stmt.targets)
    )
    word_plan = {
        "version": 1,
        "scope": "current_uploads",
        "outputs": {"calendar_csv": False, "renamed_pdf": False, "editable_docx": True},
        "needs_clarification": False,
        "clarification": None,
        "calendar_operations": [],
        "eip_calendar": {"request": "none"},
    }

    class Responses(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            assert self.path == "/v1/responses" and self.headers["Authorization"] == "Bearer fixture-dedicated"
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if body["model"] == "DeepSeek-V4-Flash":
                developer, user = body["input"]
                assert developer == {
                    "role": "developer",
                    "content": [{"type": "input_text", "text": official_prompt}],
                }
                assert (
                    set(body)
                    == {"input", "model", "store", "temperature", "text", "max_output_tokens", "litellm_metadata"}
                    and not body["store"]
                )
                assert body["litellm_metadata"]["spend_logs_metadata"] == {
                    "ai_usage_source": "official_document",
                    "ai_usage_subject": "alice",
                }
                message = user["content"][0]["text"]
                instruction = next(
                    text
                    for text in (natural, calendar_instruction, truncated, revoked)
                    if message == f"<current-user-instruction>\n{text}\n</current-user-instruction>"
                )
                planned.append(instruction)
                if instruction == revoked:
                    planner_started.set()
                    assert planner_release.wait(15)
                plan = (
                    word_plan
                    if instruction != calendar_instruction
                    else {"outputs": {"calendar_csv": True}, "eip_calendar": {"request": "preview"}}
                )
                self.send_response(200)
                self.end_headers()
                self.wfile.write(
                    json.dumps(
                        {
                            "status": "incomplete" if instruction == truncated else "completed",
                            "output_text": json.dumps(plan),
                        }
                    ).encode()
                )
                return
            observed.append(body["litellm_metadata"]["spend_logs_metadata"])
            if gate := getattr(netask, "model_gate", None):
                gate[0].set()
                assert gate[1].wait(15)
                return
            active.set()
            assert release.wait(timeout=15)
            doc = dict.fromkeys(
                (
                    "issued_date",
                    "reference_number",
                    "subject",
                    "recipient",
                    "handler_name",
                    "handling_unit",
                    "contact_phone",
                    "contact_email",
                    "sender_address",
                    "primary_recipients",
                )
            )
            doc.update(
                issued_date="2026-08-13",
                reference_number="WORK-178",
                subject="Delivery instructions for project Alpha",
            )
            doc.update(evidence=doc.copy(), filename_subject=None, filename_keywords=[])
            payload = dict(
                calendar_contract_version=2,
                group_status="related",
                read_source_ids=["S1"],
                primary_source_id="S1",
                events=[],
                document=doc,
            )
            self.send_response(200)
            self.end_headers()
            if getattr(netask, "calendar_action", None):
                from standalone_calendar_delivery import calendar_response
                payload = calendar_response(netask, body, payload)
            self.wfile.write(json.dumps({"status":"completed","output_text": json.dumps(payload)}).encode())

    server = ThreadingHTTPServer(("127.0.0.1", 4000), Responses)
    stack.callback(server.server_close)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    admitted = submit("只輸出 PDF 和 Word")
    assert admitted.status_code == 200, admitted.text
    job = admitted.json()["job_id"]
    assert active.wait(timeout=15)
    stats = client.get("http://127.0.0.1:18093/internal/runtime-capacity", headers=auth("admin")).json()
    assert (
        stats["native_manual"]["active"] == 1
        and stats["documents"]["active"] == 1
        and stats["models"]["active"] == 1
        and stats["ocr"]["active"] == 0
    )
    release.set()
    assert get("jobs/" + job, "bob").status_code == 404
    for _ in range(240):
        result = get("jobs/" + job).json()
        if result["status"] not in ("queued", "running"):
            break
        time.sleep(0.15)
    if result["status"] != "done":
        print(
            "Receipt states",
            db.execute(
                "SELECT state,kind FROM eip_native_fixture.clarification_outputs WHERE job_id=%s", (job,)
            ).fetchall(),
            flush=True,
        )
    assert result["status"] == "done", result
    assert observed == [{"ai_usage_source": "official_document", "ai_usage_subject": "alice"}], observed
    outputs = result["files"]
    assert [v["kind"] for v in outputs] == ["document_pdf", "document_docx"]
    for o in outputs:
        body = client.get(raw + o["url"], headers=auth("alice"))
        assert body.is_success
        if o["kind"] == "document_pdf":
            assert body.content == netask.pdf
        else:
            assert "word/document.xml" in ZipFile(io.BytesIO(body.content)).namelist()
        assert client.get(raw + o["url"], headers=auth("bob")).status_code == 404
    receipts = db.execute(
        "SELECT state,kind FROM eip_native_fixture.clarification_outputs WHERE owner=%s AND job_id=%s",
        (users["alice"][0], job),
    ).fetchall()
    assert sorted(receipts) == [("stored", "document_docx"), ("stored", "document_pdf"), ("stored", "eip_source")]
    db.execute("UPDATE function SET is_active=false")
    assert submit("只輸出 Word").status_code == 403
    db.execute("UPDATE function SET is_active=true,content=content||chr(10)||'# locally customized'")
    assert submit("只輸出 Word").status_code == 403
    db.execute("DELETE FROM function WHERE id='official_document_processor'")
    db.execute("UPDATE model SET user_id=%s WHERE id='official_document_processor'", (users["alice"][0],))
    assert submit("只輸出 Word").status_code == 403
    db.execute("UPDATE model SET user_id=%s WHERE id='official_document_processor'", (operator,))
    # No first-party Function exists now. The trusted admin file and stock ACL are sufficient.
    job = submit("只輸出 Word")
    assert job.status_code == 200, job.text
    for _ in range(240):
        item = get("jobs/" + job.json()["job_id"]).json()
        if item["status"] not in ("queued", "running"):
            break
        time.sleep(0.12)
    assert item["status"] == "done" and len(observed) == 1, item
    assert len(item["files"]) == 1 and item["files"][0]["kind"] == "document_docx"

    def finish(response):
        assert response.is_success, response.text
        job_id = response.json()["job_id"]
        for _ in range(180):
            result = get("jobs/" + job_id).json()
            if result["status"] not in ("queued", "running"):
                return result
            time.sleep(0.1)
        raise RuntimeError("instruction job did not finish")

    for attempt in range(2):
        ok = finish(submit(natural))
        assert ok["status"] == "done" and [item["kind"] for item in ok["files"]] == ["document_docx"], ok
        assert planned.count(natural) == 1 and len(observed) == 1
    original_pdf = netask.pdf
    import pymupdf
    netask.calendar_action = "Manual inspection"
    netask.calendar_date = "2026-12-16"
    netask.document_project = None
    netask.reviews = 0
    with pymupdf.open(stream=original_pdf, filetype="pdf") as pdf:
        pdf[0].insert_text((20,200), f"{netask.calendar_action} on {netask.calendar_date}.")
        netask.pdf = pdf.tobytes()
    before_writes = len(netask.created)
    try:
        for attempt in range(2):
            calendar_job = finish(submit(calendar_instruction))
            assert calendar_job["status"] == "done", calendar_job
            assert {v["kind"] for v in calendar_job["files"]} == {"document_pdf","document_docx","calendar_csv"}
            assert len(calendar_job["calendar_preview"]["events"]) == 1 and not "token" in calendar_job["calendar_preview"]
            assert len(netask.created) == before_writes and netask.reviews == 1
        default_job = finish(submit(""))
        assert default_job["status"] == "done" and default_job["csv_ids"]
        assert "calendar_preview" not in default_job and len(netask.created) == before_writes
    finally:
        netask.pdf = original_pdf
        netask.calendar_action = None
    model_calls = len(observed)
    for attempt in range(2):
        rejection = finish(submit(truncated))
        assert rejection["status"] == "error" and "收條" in rejection["result"] and not rejection["source_ids"]
        assert planned.count(truncated) == 1 and len(observed) == model_calls

    job = submit(revoked)
    assert planner_started.wait(15)
    assert submit(revoked).status_code == 409
    grant = db.execute("DELETE FROM access_grant WHERE id='doc-grant' RETURNING principal_id").fetchone()[0]
    planner_release.set()
    withdrawn = finish(job)
    assert withdrawn["status"] == "error" and not withdrawn["source_ids"], withdrawn
    assert submit(revoked).status_code == 403
    db.execute(
        "INSERT INTO access_grant(id,resource_type,resource_id,principal_type,principal_id,permission,created_at) VALUES('doc-grant','model','official_document_processor','user',%s,'read',1)",
        (grant,),
    )
    assert finish(submit(revoked))["status"] == "done" and planned.count(revoked) == 1
    states = db.execute(
        "SELECT state,count(*) FROM eip_native_fixture.document_analysis_results WHERE scope='eip-private-instruction-v1' GROUP BY state"
    ).fetchall()
    assert dict(states) == {"ready": 3, "unknown": 1}, states
    db.execute("DELETE FROM access_grant WHERE id='doc-grant'")
    assert (
        submit(natural).status_code == 403
        and submit("只輸出 Word").status_code == 403
        and len(observed) == model_calls
        and len(planned) == 4
    )
    print(
        "Native current-instruction planner, paid receipt replay, real ACL revocation, reviewed manual previews and document delivery passed.",
        flush=True,
    )
    print(
        "Real owner/model grants, dedicated Responses attribution, source + PDF/Word byte readback and encrypted receipts passed.",
        flush=True,
    )
    return observed
