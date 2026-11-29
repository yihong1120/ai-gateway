"""Interactive uploads through stock WebUI's chat API and the native document worker."""

import csv
import json
import os
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO, StringIO
from pathlib import Path
from threading import Thread
from uuid import uuid4
from zipfile import ZipFile

MODEL = "official_document_processor"
SUBJECT = "Delivery instructions for project Alpha"
SECOND_SUBJECT = "Inspection instructions for project Beta"
SCHEDULE = "Field inspection schedule"
REFERENCE = "Attachment 1: Field inspection schedule"


def grouped_analysis(model_input):
    # Require the actual native PDF text and physical page map from the worker.
    raw = model_input[-1]["content"][0]["text"]
    sources = json.loads(raw.split("\n", 1)[1].rsplit("\n", 1)[0])
    ids = list(sources["pages"])
    projected = "source_reading" in sources
    assert projected or ids in (["S1:P1"], ["S1:P1", "S1:P2", "S2:P1"]), ids
    if projected:
        assert sources["source_reading"]["windows"] > 1
        view = sources["sources"][0]
        assert len(view["fragment_offsets"]) == len(view["lines"])
        assert all(
            a == n and end - start == len(text)
            for (n, text), (a, start, end) in zip(view["lines"], view["fragment_offsets"])
        )
        assert "Disposable filler 2-19" not in raw
    letters = [("WORK-178", SUBJECT, "S1:P1")]
    shared = len(ids) > 1 and not projected
    if shared:
        letters.append(("WORK-181", SECOND_SUBJECT, "S1:P2"))
    groups, analyses = [], []
    for reference, subject, page in letters:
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
        doc.update(issued_date="2026-08-13", reference_number=reference, subject=subject)
        doc.update(evidence=doc.copy(), filename_subject=None, filename_keywords=[])
        assert subject in raw and reference in raw
        attachments = (
            [
                {
                    "page_ids": ["S2:P1"],
                    "reference_number": "",
                    "original_label": "Attachment 1",
                    "evidence_page_id": page,
                    "evidence_text": REFERENCE,
                }
            ]
            if shared
            else []
        )
        groups.append(
            {
                "reference_number": reference,
                "main_pages": ids if projected else [page],
                "attachments": attachments,
                "related_reference_numbers": [],
                "unread_source_ids": [],
            }
        )
        analyses.append(
            {
                "reference_number": reference,
                "analysis": {
                    "calendar_contract_version": 2,
                    "group_status": "related",
                    "read_source_ids": ["S1", "S2"] if shared else ["S1"],
                    "primary_source_id": "S1",
                    "events": [],
                    "document": doc,
                },
            }
        )
    names = [{"page_ids": ["S2:P1"], "title": SCHEDULE, "evidence_page_id": "S2:P1"}] if shared else []
    return {
        "grouping": {
            "groups": groups,
            "attachment_names": names,
            "unassigned_source_ids": list(sources["unread_sources"]),
        },
        "analysis": {"groups": analyses},
    }


def start_document_model(stack, secret):
    calls = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            assert self.path == "/v1/responses"
            assert self.headers["Authorization"] == "Bearer " + secret
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert body["litellm_metadata"]["spend_logs_metadata"] == {
                "ai_usage_source": "official_document",
                "ai_usage_subject": "native-subject",
            }
            if body["input"][-1]["content"][0]["text"].startswith("<current-user-answer>"):
                assert "第二個期限" in body["input"][-1]["content"][0]["text"]
                options = body["input"][0]["content"][0]["text"]
                assert "0: 2026/11/21" in options and "1: 2026/11/25" in options
                result = {
                    "version": 1,
                    "decision": "selected_verified_deadline",
                    "selected_deadline_index": 1,
                    "clarification": None,
                }
            elif "逐段證據索引" in body["input"][0]["content"][0]["text"]:
                text = body["input"][-1]["content"][0]["text"]
                data = json.loads(text.split("\n", 1)[1].rsplit("\n", 1)[0])
                fragments, manifest = data["fragments"], data["manifest"]
                assert manifest["fragment_count"] == len(fragments)
                result = {
                    "read_count": len(fragments),
                    "first_id": fragments[0]["id"],
                    "last_id": fragments[-1]["id"],
                    "uncertain": False,
                    "keep_ranges": [[i, i] for i, f in enumerate(fragments, 1) if "Disposable filler" not in f["text"]],
                }
            else:
                result = grouped_analysis(body["input"])
            calls.append(body)
            encoded = json.dumps({"status": "completed", "output_text": json.dumps(result)}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(encoded)))
            self.end_headers()
            self.wfile.write(encoded)

    server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 4000), Handler))
    Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    return calls


def chat_turn(client, who, model, text, attachments=()):
    head, reply = str(uuid4()), str(uuid4())
    turn = {
        "id": head,
        "role": "user",
        "content": text,
        "parentId": None,
        "childrenIds": [reply],
        "timestamp": int(time.time()),
        "files": list(attachments),
    }
    assistant = {
        "id": reply,
        "role": "assistant",
        "model": model,
        "content": "",
        "parentId": head,
        "childrenIds": [],
        "timestamp": int(time.time()),
    }
    room = client.post(
        "/api/v1/chats/new",
        headers=who,
        json={
            "chat": {
                "title": "Native worker fixture",
                "models": [model],
                "history": {
                    "messages": {head: turn, reply: assistant},
                    "currentId": reply,
                },
            }
        },
    )
    room.raise_for_status()
    return {
        "model": model,
        "chat_id": room.json()["id"],
        "id": reply,
        "user_message": turn,
        "messages": [{"role": "user", "content": text}],
        "stream": False,
    }


def make_pdf(pages):
    import pymupdf

    with pymupdf.open() as document:
        for lines in pages:
            page = document.new_page()
            for index, line in enumerate(lines):
                page.insert_text((30, 60 + 25 * index), line)
        return document.tobytes()


def upload(client, who, name, data, mime="application/pdf"):
    source = client.post("/api/v1/files/?process=false", headers=who, files={"file": (name, data, mime)})
    source.raise_for_status()
    return {
        "id": source.json()["id"],
        "type": "file",
        "name": name,
        "status": "uploaded",
    }


def check_document_fifo(db, owner, who):
    import httpx

    with httpx.Client(base_url="http://127.0.0.1:18080", trust_env=False, timeout=5) as client:
        source = upload(
            client,
            who,
            "queued.pdf",
            make_pdf([["Synthetic document behind a legacy job."]]),
        )
        turn = chat_turn(client, who, MODEL, "請處理這份公文。", [source])
        response = client.post("/api/chat/completions", headers=who, json=turn)
        assert response.status_code == 409, response.text[:300]
    assert not db.execute(
        "SELECT EXISTS(SELECT FROM company_agent.web_jobs WHERE owner=%s AND chat=%s)",
        (owner, turn["chat_id"]),
    ).fetchone()[0]


def document_jobs(db, owner, who, other, secret, calls, valves_path):
    import httpx

    original = make_pdf(
        [
            [
                "2026-08-13",
                "WORK-178",
                SUBJECT,
                "This is a synthetic PDF for the editable Word export.",
            ]
        ]
    )
    with httpx.Client(base_url="http://127.0.0.1:18080", trust_env=False, timeout=60) as client:
        attached = upload(client, who, "official.pdf", original)
        file_id = attached["id"]
        body = chat_turn(client, who, MODEL, "請處理這份公文。", [attached])
        response = client.post("/api/chat/completions", headers=who, json=body)
        assert response.is_success, (response.status_code, response.text[:500])
        answer = response.json()["choices"][0]["message"]["content"]
        row = db.execute(
            "SELECT id,status,payload,document_result FROM company_agent.web_jobs "
            "WHERE owner=%s AND kind='document' AND chat=%s AND request_id=%s",
            (owner, body["chat_id"], body["id"]),
        ).fetchone()
        assert row, answer
        job, status, payload, result = row
        payload, result = json.loads(payload), json.loads(result)
        assert status == "done", (status, result)
        assert payload["sources"] == [
            {
                "id": file_id,
                "name": "official.pdf",
                "hash": sha256(original).hexdigest(),
            }
        ], payload["sources"]
        assert payload["operation"] == "document" and payload["content_hash"]
        assert isinstance(payload["valves"], dict)
        assert {f["kind"] for f in result["files"]} == {"document_pdf", "document_docx"}
        assert len(result["files"]) == 2
        assert "### 公文組 1：WORK-178" in answer and "主文 PDF：" in answer and "主文 Word：" in answer, answer
        assert result["answer"] in answer and "未產生 CSV" in answer
        assert all(answer.count(f["url"]) == 1 for f in result["files"])
        for f in result["files"]:
            assert f["id"] in answer and f["url"] == f"/api/v1/files/{f['id']}/content?attachment=true", answer
            download = client.get(f["url"], headers=who)
            download.raise_for_status()
            if f["kind"] == "document_pdf":
                assert download.content == original
            else:
                with ZipFile(BytesIO(download.content)) as word:
                    assert SUBJECT.encode() in word.read("word/document.xml")
            meta = db.execute("SELECT user_id,meta FROM file WHERE id=%s", (f["id"],)).fetchone()
            assert meta[0] == owner and meta[1]["file_hash"] == sha256(download.content).hexdigest()
        paid = len(calls)
        assert paid >= 1
        # An operator retry of the same saved turn uses its existing, owner-bound job.
        headers = {
            "Authorization": "Bearer " + secret,
            "X-Company-WebUI-User": owner,
            "X-Company-WebUI-Chat": body["chat_id"],
            "X-Company-WebUI-Message": body["id"],
            "X-Company-WebUI-User-Message": body["user_message"]["id"],
            "X-Company-WebUI-Task": "",
        }
        uri = "http://127.0.0.1:18082/v1/chat/completions"
        retry = client.post(uri, headers=headers, json={"model": MODEL, "messages": body["messages"]})
        assert retry.is_success and all(f["id"] in retry.text for f in result["files"]), retry.text[:500]
        assert db.execute(
            "SELECT count(*) FROM company_agent.web_jobs WHERE owner=%s AND kind='document' AND chat=%s",
            (owner, body["chat_id"]),
        ).fetchone() == (1,)
        assert len(calls) == paid
        check_grouped(db, client, who, owner, calls)
        check_continuation(db, client, who, owner, calls, body, file_id, headers)
        check_batch_edges(db, client, who, owner, calls, attached, valves_path)
        paid = len(calls)
        foreign = upload(client, other, "foreign.pdf", original)
        other_turn = chat_turn(client, who, MODEL, "請處理這份公文。", [foreign])
        denied = client.post("/api/chat/completions", headers=who, json=other_turn)
        assert denied.status_code in (403, 404, 422), (
            denied.status_code,
            denied.text[:300],
        )
        assert (
            not db.execute(
                "SELECT EXISTS(SELECT FROM company_agent.web_jobs WHERE owner=%s AND chat=%s)",
                (owner, other_turn["chat_id"]),
            ).fetchone()[0]
            and len(calls) == paid
        )
        # A normal owner loses read permission for the model while the original files remain intact.
        db.execute(
            "DELETE FROM access_grant WHERE resource_type='model' AND resource_id=%s AND principal_id=%s",
            (MODEL, owner),
        )
        denied = client.post(uri, headers=headers, json={"model": MODEL, "messages": body["messages"]})
        assert denied.status_code == 403 and len(calls) == paid
        assert db.execute("SELECT status FROM company_agent.web_jobs WHERE id=%s", (job,)).fetchone() == ("done",)
    print(
        "Verified stock document chat, shared attachment, PDF/Word downloads, encrypted reminder selection, private CSV, billing and replay.",
        flush=True,
    )


def check_grouped(db, client, who, owner, calls):
    import pymupdf

    letters = make_pdf(
        [
            ["2026-08-13", "WORK-178", SUBJECT, REFERENCE],
            ["2026-08-13", "WORK-181", SECOND_SUBJECT, REFERENCE],
        ]
    )
    schedule = make_pdf(
        [
            [
                SCHEDULE,
                "Two project teams share this source attachment.",
                "Engineering team assignment list and site directions for the current project.",
            ]
        ]
    )
    attached = [
        upload(client, who, "01-letters.pdf", letters),
        upload(client, who, "02-attachment.pdf", schedule),
    ]
    turn = chat_turn(client, who, MODEL, "請將兩份公文及共用附件分組。", attached)
    before = len(calls)
    # A retry from a second tab may overlap the first model call.
    with ThreadPoolExecutor(max_workers=2) as pool:
        requests = [pool.submit(client.post, "/api/chat/completions", headers=who, json=turn) for _ in range(2)]
        replies = [request.result() for request in requests]
    assert all(r.is_success for r in replies), [(r.status_code, r.text[:350]) for r in replies]
    (row,) = db.execute(
        "SELECT status,document_result,error_code FROM company_agent.web_jobs WHERE owner=%s AND chat=%s",
        (owner, turn["chat_id"]),
    ).fetchall()
    assert row[0] == "done", (row[0], row[2], replies[0].text[:450])
    saved = json.loads(row[1])
    files = saved["files"]
    shared = [{f["id"] for f in g["files"] if f.get("part") == "Attachment 1"} for g in saved["groups"]]
    assert len(shared) == 2 and len(shared[0]) == 2 and shared[0] == shared[1]
    assert saved["answer"].count("Attachment 1 PDF：") == 2 and saved["answer"].count("Attachment 1 Word：") == 2
    assert len(calls) == before + 1 and len(files) == 6, (
        len(calls) - before,
        len(files),
    )
    found = {"document_pdf": [], "document_docx": []}
    markers = [
        SUBJECT,
        SECOND_SUBJECT,
        "Two project teams share this source attachment.",
    ]
    for f in files:
        assert all(f["id"] in reply.text for reply in replies)
        item = client.get(f["url"], headers=who)
        item.raise_for_status()
        if f["kind"] == "document_pdf":
            with pymupdf.open(stream=item.content, filetype="pdf") as pdf:
                assert len(pdf) == 1
                content = pdf[0].get_text()
        else:
            with ZipFile(BytesIO(item.content)) as word:
                content = word.read("word/document.xml").decode()
        match = [m for m in markers if m in content]
        assert len(match) == 1, (f["kind"], match)
        found[f["kind"]].extend(match)
    assert all(sorted(items) == sorted(markers) for items in found.values()), found


def check_batch_edges(db, client, who, owner, calls, attached, valves_path):
    def run(files):
        turn = chat_turn(client, who, MODEL, "請處理這批公文。", files)
        reply = client.post("/api/chat/completions", headers=who, json=turn)
        assert reply.is_success, (reply.status_code, reply.text[:300])
        status, raw = db.execute(
            "SELECT status,document_result FROM company_agent.web_jobs WHERE owner=%s AND chat=%s",
            (owner, turn["chat_id"]),
        ).fetchone()
        return status, json.loads(raw)

    # A blank PDF needs OCR; the fixture deliberately has no OCR endpoint.
    unread = upload(client, who, "unread.pdf", make_pdf([[]]))
    before = len(calls)
    status, result = run([attached, unread])
    assert status == "partial" and len(calls) == before + 1, (status, result)
    assert any("unread.pdf" in w for w in result["warnings"])
    assert result["groups"][0]["source_file_ids"] == [attached["id"]]
    assert {f["kind"] for f in result["files"]} == {"document_pdf", "document_docx"}
    for f in result["files"]:
        (meta,) = db.execute("SELECT meta FROM file WHERE id=%s", (f["id"],)).fetchone()
        assert meta["eip_group_source_ids"] == [attached["id"]]
    before = len(calls)
    status, result = run([unread])
    assert status == "partial" and result["groups"] == [] and result["files"] == []
    assert any("unread.pdf" in w for w in result["warnings"]) and len(calls) == before
    config = valves_path.read_bytes()
    try:
        v = json.loads(config)
        v.update(cloud_ocr_text_max_input_characters=2000)
        valves_path.write_text(json.dumps(v))
        pages = [["2026-08-13", "WORK-178", SUBJECT]]
        pages.extend([[f"Disposable filler {p}-{i}. " + "unrelated. " * 5 for i in range(20)] for p in range(3)])
        data = make_pdf(pages)
        long = upload(client, who, "evidence.pdf", data)
        before = len(calls)
        status, result = run([long])
        assert status == "done" and len(calls) > before + 2, (status, result, len(calls) - before)
        assert result["groups"][0]["source_file_ids"] == [long["id"]]
        pdf = next(f for f in result["files"] if f["kind"] == "document_pdf")
        assert client.get(pdf["url"], headers=who).content == data
        count = len(calls)
        status, replay = run([long])
        assert status == "done" and replay["groups"] and len(calls) == count
    finally:
        valves_path.write_bytes(config)
    print("Verified mixed unread, all unread, complete evidence windows and cached replay.", flush=True)


def continue_turn(client, who, previous, text, *, sibling=False):
    chat_id = previous["chat_id"]
    path = f"/api/v1/chats/{chat_id}"
    current = client.get(path, headers=who)
    current.raise_for_status()
    saved = current.json()["chat"]
    head, reply = str(uuid4()), str(uuid4())
    history = saved["history"]
    messages = history["messages"]
    parent = previous["user_message"]["parentId"] if sibling else previous["id"]
    if parent is not None:
        messages[parent].setdefault("childrenIds", []).append(head)
    messages[head] = {
        "id": head,
        "role": "user",
        "content": text,
        "parentId": parent,
        "childrenIds": [reply],
        "files": [],
        "timestamp": int(time.time()),
    }
    messages[reply] = {
        "id": reply,
        "role": "assistant",
        "model": previous["model"],
        "content": "",
        "parentId": head,
        "childrenIds": [],
        "timestamp": int(time.time()),
    }
    history["currentId"] = reply
    update = client.post(path, headers=who, json={"chat": saved})
    update.raise_for_status()
    return {
        **previous,
        "id": reply,
        "user_message": messages[head],
        "messages": [{"role": "user", "content": text}],
    }


def check_continuation(db, client, who, owner, calls, previous, source, headers):
    body = continue_turn(client, who, previous, "請選第二個期限，提前兩天提醒我。")
    chat_id, head, reply = body["chat_id"], body["user_message"]["id"], body["id"]
    (generation,) = db.execute(
        "SELECT coalesce(hash,'') FROM file WHERE id=%s AND user_id=%s", (source, owner)
    ).fetchone()
    fingerprint = "sha256:" + sha256((source + chr(31) + generation).encode()).hexdigest()
    cli = [
        Path(os.environ["RUST_EIP_BIN_DIR"]) / "document-continuation",
        "--owner",
        owner,
        "--chat",
        chat_id,
    ]
    pending = {
        "calendar_rows": [
            {
                "Subject": subject,
                "Start Date": day,
                "End Date": day,
                "All day event": "真",
                "Private": "真",
            }
            for subject, day in [
                ("Alpha deadline", "2026/11/21"),
                ("Beta deadline", "2026/11/25"),
            ]
        ],
        "job_plan": {
            "calendar_operations": [
                {
                    "operation": "add_relative_reminder",
                    "target": "single_verified_deadline",
                    "offset_days": -2,
                    "title": "交件提醒",
                    "all_day": True,
                }
            ]
        },
        "selected_deadline_indices": [],
        "unresolved_operation_index": 0,
        "source_file_ids": [source],
        "csv_base_name": "公文行事曆.csv",
        "batch_mode": False,
    }
    protected = json.loads(
        subprocess.check_output(
            [*cli, "put", fingerprint, "--ttl", "120"],
            text=True,
            input=json.dumps(pending),
        )
    )
    before = len(calls)
    answer = client.post("/api/chat/completions", headers=who, json=body)
    assert answer.is_success, (answer.status_code, answer.text[:400])
    row = db.execute(
        "SELECT status,payload,document_result,error_code FROM company_agent.web_jobs "
        "WHERE owner=%s AND chat=%s AND request_id=%s",
        (owner, chat_id, reply),
    ).fetchone()
    assert row and row[0] == "done", (row and (row[0], row[3]), answer.text[:400])
    payload, result = map(json.loads, row[1:3])
    assert payload["generation"] == protected["generation"] and payload["fingerprint"] == fingerprint
    assert payload["sources"] == [] and payload["operation"] == "document_continuation"
    (f,) = result["files"]
    assert f["id"] in answer.text and f["kind"] == "calendar_csv_pending_reminder"
    response = client.get(f["url"], headers=who)
    response.raise_for_status()
    entries = list(csv.DictReader(StringIO(response.content.decode("utf-8-sig"))))
    assert {(r["Subject"], r["Start Date"]) for r in entries} == {
        ("Alpha deadline", "2026/11/21"),
        ("Beta deadline", "2026/11/25"),
        ("交件提醒：Beta deadline", "2026/11/23"),
    }, entries
    replay = client.post(
        "http://127.0.0.1:18082/v1/chat/completions",
        headers={
            **headers,
            "X-Company-WebUI-Message": reply,
            "X-Company-WebUI-User-Message": head,
        },
        json={"model": MODEL, "messages": body["messages"]},
    )
    assert replay.is_success and f["id"] in replay.text and len(calls) == before + 1
    assert db.execute(
        "SELECT count(*) FROM company_agent.web_jobs WHERE owner=%s AND chat=%s AND request_id=%s",
        (owner, chat_id, reply),
    ).fetchone() == (1,)
    assert json.loads(subprocess.check_output([*cli, "get"])) is None
    assert json.loads(subprocess.check_output([*cli, "review"])) is None
