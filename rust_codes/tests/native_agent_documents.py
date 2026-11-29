"""A public Company Agent uses personally billed EIP attachment processing and independent file review."""

import json
from hashlib import sha256
from io import BytesIO
from zipfile import ZipFile

from native_document_jobs import SUBJECT, chat_turn, make_pdf


def model_reply(mode, payload):
    assert payload["user"] == "native-subject" and not payload.get("tools")
    assert payload["metadata"]["spend_logs_metadata"] == {"ai_usage_source": "company_agent"}
    assert payload["num_retries"] == payload["max_fallbacks"] == 0 and payload["fallbacks"] == []
    mode.analysis_calls += 1
    raw = payload["messages"][1]["content"]
    assert SUBJECT in raw and "WORK-178" in raw
    document = dict.fromkeys(
        [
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
        ]
    )
    document.update(issued_date="2026-08-13", reference_number="WORK-178", subject=SUBJECT)
    document.update(evidence=document.copy(), filename_subject=None, filename_keywords=[])
    result = {
        "calendar_contract_version": 2,
        "group_status": "related",
        "read_source_ids": ["S1"],
        "primary_source_id": "S1",
        "events": [],
        "document": document,
    }
    return {
        "id": "paid-attachment",
        "model": payload["model"],
        "choices": [
            {"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": json.dumps(result)}}
        ],
        "usage": {"prompt_tokens": 20, "completion_tokens": 12, "total_tokens": 32},
    }


def model_step(mode, payload, step):
    if step == 0:
        return "delegate_eip", {"task": "處理本人收件匣公文附件，產生可下載的文件。"}
    if step == 1:
        return "eip_query", {"folder": "inbox", "start": "2026-11-20", "end": "2026-11-24", "page": 0}
    if step == 2:
        (doc,) = json.loads(payload["messages"][-1]["content"])["documents"]
        return "eip_attachments", {"handle": doc["handle"]}
    if step == 3:
        (source,) = json.loads(payload["messages"][-1]["content"])["attachments"]
        mode.attachment_handle = source["handle"]
    if step in (3, 4):
        if step == 4:
            receipt = json.loads(payload["messages"][-1]["content"])
            assert receipt["status"] in ("done", "partial") and not receipt["has_deadlines"], receipt
            mode.document_drafts = receipt["files"]
            assert {f["name"].rsplit(".", 1)[-1] for f in mode.document_drafts} == {"pdf", "docx"}
        return "eip_process_attachments", {"handles": [mode.attachment_handle]}
    if step == 5:
        assert json.loads(payload["messages"][-1]["content"])["files"] == mode.document_drafts
    ids = [f["id"] for f in mode.document_drafts]
    if step == 6:
        return "delegate_reviewer", {"task": "請讀取 PDF 與 Word 兩份公文成果。", "context": " ".join(ids)}
    if step in (7, 8, 9):
        if step >= 8:
            result = json.loads(payload["messages"][-1]["content"])
            assert (
                SUBJECT in json.dumps(result["blocks"]) and result["sha256"] == mode.document_drafts[step - 8]["sha256"]
            )
        if step < 9:
            return "inspect_artifact", {"artifact_id": ids[step - 7]}
    assert step in (5, 9, 10), step
    return ("complete_job" if step == 10 else "complete_assignment"), {
        "outcome": "completed",
        "summary": "已處理 WORK-178，未發現期限。",
        "artifact_ids": ids,
    }


def check(mode, db, client, owner, who, other):
    mode.source = "paid_document"
    mode.steps.clear()
    mode.server.fixture_pdf = make_pdf([["2026-08-13", "WORK-178", SUBJECT, "For information only."]])
    mode.server.file_reads = 0
    mode.analysis_calls = 0
    turn = chat_turn(
        client,
        who,
        "company_work_assistant",
        "請查我 2026-11-20 至 2026-11-24 的 EIP 收件匣，完整處理公文附件，產製 PDF 與 Word。",
    )
    reply = client.post("/api/chat/completions", headers=who, json=turn)
    row = db.execute(
        "SELECT w.status,w.engine_job,j.result FROM company_agent.web_jobs w LEFT JOIN company_agent.jobs j ON (j.id,j.owner)=(w.engine_job,w.owner) WHERE w.owner=%s AND w.chat=%s",
        (owner, turn["chat_id"]),
    ).fetchone()
    assert reply.is_success and row and row[0] == "done", (
        reply.status_code,
        mode.steps,
        row and row[0],
        reply.text[:440],
    )
    assert len(mode.steps) == 11 and mode.server.file_reads == 1 and 1 <= mode.analysis_calls <= 2
    final = json.loads(row[2])
    assert not final["artifact_review"]["unreviewed_ids"]
    ids = {f["id"] for f in mode.document_drafts}
    assert ids == {f["id"] for f in final["artifact_review"]["read_by_reviewer"]}
    assert db.execute(
        "SELECT count(*) FROM company_agent.tool_receipts WHERE job=%s AND name='billed_analysis' AND result::jsonb->>'purpose'='attachment'",
        (row[1],),
    ).fetchone() == (mode.analysis_calls,)
    assert db.execute(
        "SELECT count(*) FROM company_agent.tool_receipts WHERE job=%s AND name='eip_process_attachments' AND result IS NOT NULL",
        (row[1],),
    ).fetchone() == (1,)
    assert db.execute("SELECT count(*) FROM company_agent.eip_calendar_sources WHERE job=%s", (row[1],)).fetchone() == (
        0,
    )
    for file in mode.document_drafts:
        route = f"/agents/artifacts/{file['id']}"
        response = client.get(route, headers=who)
        assert response.is_success and sha256(response.content).hexdigest() == file["sha256"], (
            route,
            response.status_code,
        )
        assert not client.get(route, headers=other).is_success
        if file["name"].endswith(".pdf"):
            assert response.content == mode.server.fixture_pdf
        else:
            assert SUBJECT.encode() in ZipFile(BytesIO(response.content)).read("word/document.xml")
    print(
        "Verified personally billed Agent attachment, semantic replay, two reviewed private downloads and zero calendar writes.",
        flush=True,
    )
