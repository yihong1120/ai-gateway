"""Production WebUI Office policy, including isolated read-only assignments and typed receipts."""
import json
from hashlib import sha256
from io import BytesIO

from native_document_jobs import chat_turn
from native_revision_jobs import finish

NAME = "checked.docx"
TEXT = "Inspection 45"


class SpecialistOffice:
    expected_steps = 18

    def __init__(self):
        self.attempts = 0
        self.artifact = None

    def model_step(self, payload):
        assert payload["user"] == "native-subject"
        self.attempts += 1
        n = self.attempts
        offered = {tool["function"]["name"] for tool in payload["tools"]}
        receipts = [json.loads(msg["content"]) for msg in payload["messages"] if msg["role"] == "tool"]
        last = receipts[-1] if receipts else {}
        assignment = {"task": "Write the inspection record", "work_key": "record", "outputs": [NAME]}
        read_only = {"task": "Check the summary only", "work_key": "summary", "outputs": []}
        if "complete_job" in offered:
            assert "plan_delivery" in offered and "delegate_document" in offered
            assert not offered.intersection({"create_word", "create_text", "create_spreadsheet", "analyze_spreadsheet", "edit_artifact_text_run"})
        if n in (2, 3, 4, 6, 7, 12, 14):
            assert last.get("status") == "error", (n, last)
        if n == 1:
            return finish("complete_job", [])
        if n == 2:
            # A provider can return an unoffered tool. The server checks it again.
            return "create_word", {"name": NAME, "title": "Receipt", "paragraphs": [{"text": TEXT}]}
        if n == 3:
            return "delegate_document", assignment
        if n == 4:
            return "plan_delivery", {"files": [{"name": NAME, "texts": [{"text": TEXT}]}]}
        if n == 5:
            return "delegate_document", {k: v for k, v in assignment.items() if k != "work_key"}
        if n == 6:
            return "delegate_data", assignment
        if n == 7:
            return "delegate_document", assignment
        if n == 8:
            assert "create_word" in offered and "complete_job" not in offered
            return "create_word", {"name": NAME, "title": "Record", "paragraphs": [{"text": TEXT}]}
        if n == 9:
            assert last["name"] == NAME and len(last["sha256"]) == 64
            self.artifact = last["id"]
            return finish("complete_assignment", [self.artifact])
        if n == 10:
            return "delegate_document", read_only
        if n == 11:
            return finish("complete_assignment", [self.artifact])
        if n == 12:
            return finish("complete_assignment", [])
        if n == 13:
            return "delegate_document", {**read_only, "work_key": "second-summary"}
        if n == 14:
            return "validate_delivery", {}
        if n == 15:
            assert len(last["validations"]) == 1 and last["validations"][0]["valid"]
            return "delegate_reviewer", {"task": "Inspect the final text", "work_key": "review", "context": self.artifact}
        if n == 16:
            return "inspect_artifact", {"artifact_id": self.artifact}
        if n == 17:
            assert any(TEXT in b["text"] for b in last["blocks"])
            return finish("complete_assignment", [self.artifact])
        if n == 18:
            return finish("complete_job", [self.artifact])
        raise AssertionError((n, last))

    def exercise(self, db, owner, who, other, config):
        import httpx
        from docx import Document
        with httpx.Client(base_url=config["WEBUI_URL"], trust_env=False, timeout=90) as client:
            turn = chat_turn(client, who, "company_work_assistant", f"請建立 {NAME}，內容為 {TEXT}。")
            response = client.post("/api/chat/completions", headers=who, json=turn)
            response.raise_for_status()
            status, job, result, final = db.execute(
                "SELECT w.status,j.id,j.result,j.delivery_finalized FROM company_agent.web_jobs w "
                "JOIN company_agent.jobs j ON (j.id,j.owner)=(w.engine_job,w.owner) "
                "WHERE w.chat=%s AND w.request_id=%s AND w.owner=%s", (turn["chat_id"], turn["id"], owner)
            ).fetchone()
            details = json.loads(result)
            assert status == "done" and final, (status, details)
            assert details["office_execution_mode"] == "specialist" and details["orchestration_mode"] == "hybrid"
            assert details["model_steps"] == self.expected_steps
            assert db.execute(
                "SELECT work_key FROM company_agent.assignment_claims WHERE owner=%s AND job=%s ORDER BY sequence",
                (owner, job)
            ).fetchall() == [("record",), ("summary",), ("review",)]
            [(ident, digest)] = db.execute(
                "SELECT id,sha FROM company_agent.artifacts WHERE owner=%s AND job=%s AND name=%s AND lifecycle='final'",
                (owner, job, NAME),
            ).fetchall()
            response = client.get(f"/agents/artifacts/{ident}", headers=who)
            assert response.is_success and sha256(response.content).hexdigest() == digest
            assert TEXT in [para.text for para in Document(BytesIO(response.content)).paragraphs]
            assert client.get(f"/agents/artifacts/{ident}", headers=other).status_code in (403, 404)
            assert client.post("/api/chat/completions", headers=who, json=turn).status_code == 409
        print("Stock WebUI enforced the delivery plan and specialist roles, rejected seven invalid actions, then delivered the independently reviewed Word file.", flush=True)
