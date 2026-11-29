"""A stock Agent proposal followed by a browser-owned Netask preview."""

import json

from native_document_jobs import chat_turn

EVENT = "Survey team review"


def model_step(mode, payload, step):
    if step == 0:
        return "delegate_eip", {"task": "準備全天的私人行程草稿。"}
    if step == 1:
        event = {
            "subject": EVENT,
            "start_date": "2026-11-25",
            "end_date": "2026-11-25",
            "all_day": True,
        }
        return "eip_calendar_prepare", {"events": [event]}
    if step == 2:
        result = json.loads(payload["messages"][-1]["content"])
        assert (
            result["status"] == "prepared_not_written"
            and result["events"][0]["subject"] == EVENT
        ), result
        (mode.draft,) = result["files"]
    if step == 3:
        return "delegate_reviewer", {
            "task": "核對行程 CSV 的主旨與日期。",
            "context": mode.draft["id"],
            "outputs": [],
        }
    if step == 4:
        assert mode.draft["id"] in json.dumps(payload["messages"])
        return "inspect_artifact", {"artifact_id": mode.draft["id"]}
    if step == 5:
        result = json.loads(payload["messages"][-1]["content"])
        assert result["sha256"] == mode.draft["sha256"] and EVENT in json.dumps(
            result["blocks"]
        ), result
    assert step in (2, 5, 6)
    name = "complete_job" if step == 6 else "complete_assignment"
    return name, {
        "outcome": "completed",
        "summary": f"已準備 {EVENT} 私人行程草稿。",
        "artifact_ids": [mode.draft["id"]],
    }


def check(mode, db, client, owner, who, other, config):
    mode.steps.clear()
    mode.source = "calendar"
    body = chat_turn(
        client,
        who,
        "company_work_assistant",
        f"請準備 2026/11/25 全天的私人行程「{EVENT}」，交給我預覽。",
    )
    reply = client.post("/api/chat/completions", headers=who, json=body)
    assert reply.is_success and EVENT in reply.text, (
        reply.status_code,
        reply.text[:500],
        mode.steps,
    )
    (stored,) = db.execute(
        "SELECT j.result FROM company_agent.web_jobs w JOIN company_agent.jobs j ON w.engine_job=j.id AND w.owner=j.owner "
        "WHERE w.owner=%s AND w.chat=%s AND w.status='done'",
        (owner, body["chat_id"]),
    ).fetchone()
    result = json.loads(stored)
    assert (
        result["review_status"] == "advisory_returned"
        and not result["artifact_review"]["unreviewed_ids"]
    )
    assert any(
        r["id"] == mode.draft["id"] and r["sha256"] == mode.draft["sha256"]
        for r in result["artifact_review"]["read_by_reviewer"]
    )
    assert not mode.server.previews and len(mode.reads) == 1
    route = "/agents/calendar/preview"
    headers = {"Origin": config["EIP_WEBUI_ORIGIN"], "X-Company-Action": "1"}
    foreign = client.post(
        route, headers={**headers, **other}, json={"artifact_id": mode.draft["id"]}
    )
    assert not foreign.is_success and not mode.server.previews
    own = client.post(
        route, headers={**headers, **who}, json={"artifact_id": mode.draft["id"]}
    )
    assert own.is_success, (own.status_code, own.text[:400])
    preview = own.json()
    assert preview["account"] == "first" and preview["token"]
    (event,) = preview["events"]
    assert event["status"] == "new" and event["row"]["Subject"] == EVENT, event
    assert len(mode.server.previews) == 1 and mode.server.previews[0][0][0] == EVENT
