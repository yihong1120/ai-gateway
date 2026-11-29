"""Exercise the actual delegated worker through a stock WebUI chat and protected artifact downloads."""

import json
from hashlib import sha256
from io import BytesIO

from native_document_jobs import chat_turn


class OfficeDelivery:
    expected_steps = 14

    def __init__(self):
        self.attempts = 0
        self.ids = {}

    def model_step(self, payload):
        assert payload["user"] == "native-subject"
        offered = [t["function"]["name"] for t in payload["tools"]]
        history = payload["messages"]
        tool_results = [json.loads(m["content"]) for m in history if m["role"] == "tool"]
        self.attempts += 1
        n = self.attempts
        files = [
            {"name": "record.docx", "texts": [{"text": "Pier 17 inspected"}]},
            {
                "name": "metrics.xlsx",
                "sheet_names": ["Results"],
                "cells": [{"sheet": "Results", "cell": "B2", "expected": 17}],
            },
        ]
        draft = ["record.docx", "metrics.xlsx"]
        if n == 1:
            tool, answer = "plan_delivery", {"files": files}
        elif n in (2, 5):
            i = int(n == 5)
            tool = ["delegate_document", "delegate_data"][i]
            answer = {"task": "Create " + draft[i], "work_key": ["word", "workbook"][i], "outputs": [draft[i]]}
        elif n == 3:
            tool, answer = "create_word", {
                "name": draft[0],
                "title": "Inspection",
                "paragraphs": [{"text": "Pier 17 inspected"}],
            }
        elif n == 6:
            tool, answer = "create_spreadsheet", {
                "name": draft[1],
                "sheets": [{"name": "Results", "rows": [["Quantity", "Value"], ["Total", 17]]}],
            }
        elif n in (4, 7):
            f = tool_results[-1]
            assert f["name"] == draft[int(n == 7)] and len(f["sha256"]) == 64
            self.ids[f["name"]] = f["id"]
            tool, answer = "complete_assignment", {
                "outcome": "completed",
                "summary": "Draft created",
                "artifact_ids": [f["id"]],
            }
        elif n in (8, 14):
            tool, answer = "complete_job", {
                "outcome": "completed",
                "summary": "Archive ready",
                "artifact_ids": list(self.ids.values()),
            }
        elif n == 9:
            assert tool_results[-1]["status"] == "error", tool_results[-1]
            tool, answer = "validate_delivery", {}
        elif n == 10:
            checks = tool_results[-1]["validations"]
            assert len(checks) == 2 and all(r["valid"] and r["checks"] for r in checks)
            tool, answer = "delegate_reviewer", {
                "task": "Read the two drafts and verify their contents",
                "context": json.dumps(self.ids),
            }
        elif n in (11, 12):
            if n == 12:
                assert any("Pier 17 inspected" in r["text"] for r in tool_results[-1]["blocks"])
            tool, answer = "inspect_artifact", {"artifact_id": self.ids[draft[int(n == 12)]]}
        elif n == 13:
            assert tool_results[-1]["spreadsheet"]["rows"][1]["cells"][1]["value"] == 17
            tool, answer = "complete_assignment", {
                "outcome": "completed",
                "summary": "Read both drafts",
                "artifact_ids": list(self.ids.values()),
            }
        else:
            raise AssertionError(("unexpected model call", n, tool_results[-1:]))
        assert tool in offered, (n, tool, offered)
        return tool, answer

    def exercise(self, db, owner, who, other, config):
        import httpx
        from docx import Document
        from openpyxl import load_workbook

        with httpx.Client(base_url=config["WEBUI_URL"], trust_env=False, timeout=65) as client:
            turn = chat_turn(
                client, who, "company_work_assistant", "請製作 record.docx（含 Pier 17 inspected）及 metrics.xlsx。"
            )
            answer = client.post("/api/chat/completions", headers=who, json=turn)
            assert answer.is_success, (answer.status_code, answer.text[:600])
            status, result, engine_job, finalised = db.execute(
                "SELECT w.status,j.result,j.id,j.delivery_finalized FROM company_agent.web_jobs w "
                "JOIN company_agent.jobs j ON (j.id,j.owner)=(w.engine_job,w.owner) "
                "WHERE w.chat=%s AND w.request_id=%s AND w.owner=%s",
                (turn["chat_id"], turn["id"], owner),
            ).fetchone()
            assert answer.is_success and status == "done" and finalised, (status, result[:3000])
            result = json.loads(result)
            assert len(result["delivery_validation"]) == 2 and len(result["artifact_review"]["read_by_reviewer"]) == 2
            assert result["model_steps"] == self.expected_steps
            rows = db.execute(
                "SELECT id,name,sha,lifecycle FROM company_agent.artifacts " "WHERE owner=%s AND job=%s ORDER BY name",
                (owner, engine_job),
            ).fetchall()
            assert len(rows) == 2
            for ident, name, digest, state in rows:
                path = f"/agents/artifacts/{ident}"
                fetched = client.get(path, headers=who)
                assert fetched.is_success and sha256(fetched.content).hexdigest() == digest and state == "final"
                assert client.get(path, headers=other).status_code in (403, 404)
                if name.endswith(".docx"):
                    assert "Pier 17 inspected" in [p.text for p in Document(BytesIO(fetched.content)).paragraphs]
                else:
                    assert load_workbook(BytesIO(fetched.content), read_only=True)["Results"]["B2"].value == 17
            assert db.execute(
                "SELECT count(*) FROM company_agent.assignment_claims WHERE owner=%s AND job=%s", (owner, engine_job)
            ).fetchone() == (2,)
            assert db.execute(
                "SELECT count(*) FROM company_agent.artifact_validations WHERE owner=%s AND job=%s", (owner, engine_job)
            ).fetchone() == (2,)
            assert client.post("/api/chat/completions", headers=who, json=turn).status_code == 409
            print(
                "Stock WebUI delegated two new Office files, rejected early completion, verified Word text and Excel cells, and downloaded the reviewed final bytes.",
                flush=True,
            )
