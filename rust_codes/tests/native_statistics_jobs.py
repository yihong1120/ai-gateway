"""A verified spreadsheet statistic feeding a new and independently reviewed Word report."""

import json
from hashlib import sha256
from io import BytesIO

from native_document_jobs import chat_turn, upload

RANGE = {
    "root": "uploads",
    "path": "input_1.xlsx",
    "sheet": "Survey",
    "column": 2,
    "start_row": 2,
    "end_row": 6,
}
REPORT = "statistics.docx"


class StatisticsDelivery:
    expected_steps = 13

    def __init__(self):
        self.attempts = 0

    def model_step(self, payload):
        assert payload["user"] == "native-subject"
        self.attempts += 1
        n = self.attempts
        history = payload["messages"]
        results = [json.loads(m["content"]) for m in history if m["role"] == "tool"]
        if n == 1:
            spec = {
                "name": REPORT,
                "texts": [
                    {
                        "text": "Sum: {value}",
                        "statistic": {"key": "qa", "metric": "sum"},
                    }
                ],
            }
            name, args = (
                "plan_delivery",
                {"statistics": [{**RANGE, "key": "qa"}], "files": [spec]},
            )
        elif n in (2, 6):
            if n == 6:
                assert self.proof in json.dumps(history)
            name, args = (
                "delegate_document",
                {
                    "task": "Create the verified Word report.",
                    "work_key": "report",
                    "outputs": [REPORT],
                    "requires_evidence": ["invented-proof" if n == 2 else self.proof],
                },
            )
        elif n == 3:
            assert results[-1]["status"] == "error", results[-1]
            name, args = (
                "delegate_data",
                {
                    "task": "Compute the numeric total of Survey column B.",
                    "outputs": [],
                },
            )
        elif n == 4:
            name, args = "analyze_spreadsheet", RANGE
        elif n == 5:
            evidence = results[-1]["statistics_evidence"]
            assert (
                evidence["result"]["sum"] == 30 and evidence["result"]["count"] == 2
            ), evidence
            self.proof = evidence["evidence_id"]
            name, args = (
                "complete_assignment",
                {
                    "outcome": "completed",
                    "summary": "Verified total 30.",
                    "artifact_ids": [],
                },
            )
        elif n == 7:
            assert self.proof in json.dumps(
                history
            ) and "constant_numeric_v1" in json.dumps(history)
            name, args = (
                "create_word",
                {
                    "name": REPORT,
                    "title": "Survey metrics",
                    "paragraphs": [{"text": "Sum: 30"}],
                },
            )
        elif n == 8:
            assert results[-1]["name"] == REPORT
            self.artifact = results[-1]["id"]
            name, args = (
                "complete_assignment",
                {
                    "outcome": "completed",
                    "summary": "Draft created.",
                    "artifact_ids": [self.artifact],
                },
            )
        elif n == 9:
            name, args = "validate_delivery", {}
        elif n == 10:
            (check,) = results[-1]["validations"]
            assert check["valid"] and self.proof in check["evidence_ids"], check
            name, args = (
                "delegate_reviewer",
                {"task": "Verify the report states Sum: 30.", "context": self.artifact},
            )
        elif n == 11:
            name, args = "inspect_artifact", {"artifact_id": self.artifact}
        elif n == 12:
            assert any("Sum: 30" in block["text"] for block in results[-1]["blocks"])
            name, args = (
                "complete_assignment",
                {
                    "outcome": "completed",
                    "summary": "Reviewed the final number.",
                    "artifact_ids": [self.artifact],
                },
            )
        else:
            assert n == self.expected_steps
            name, args = (
                "complete_job",
                {
                    "outcome": "completed",
                    "summary": "Survey verified.",
                    "artifact_ids": [self.artifact],
                },
            )
        assert name in [t["function"]["name"] for t in payload["tools"]], (n, name)
        return name, args

    @staticmethod
    def exercise(db, owner, who, other, config):
        import httpx
        from docx import Document
        from openpyxl import Workbook

        wb = Workbook()
        ws = wb.active
        ws.title = "Survey"
        for row in (
            ("Record", "Value"),
            ("one", 12),
            ("two", 18),
            ("text", "100"),
            ("formula", "=6*100"),
            ("flag", True),
        ):
            ws.append(row)
        data = BytesIO()
        wb.save(data)
        original = data.getvalue()
        with httpx.Client(
            base_url=config["WEBUI_URL"], trust_env=False, timeout=75
        ) as client:
            owned = upload(
                client,
                who,
                "survey.xlsx",
                original,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            )
            turn = chat_turn(
                client,
                who,
                "company_work_assistant",
                "請讀取 survey.xlsx 的 Survey 表 B2 至 B6，統計數值合計並產生 statistics.docx。",
                [owned],
            )
            answer = client.post("/api/chat/completions", headers=who, json=turn)
            assert answer.is_success, (answer.status_code, answer.text[:500])
            row = db.execute(
                "SELECT w.status,j.result,j.id,j.delivery_finalized FROM company_agent.web_jobs w JOIN company_agent.jobs j ON (w.engine_job,w.owner)=(j.id,j.owner) "
                "WHERE w.owner=%s AND w.chat=%s AND w.request_id=%s",
                (owner, turn["chat_id"], turn["id"]),
            ).fetchone()
            assert row and row[0] == "done" and row[3], (
                answer.text[:500],
                row and row[0:2],
            )
            _, result, job, _ = row
            result = json.loads(result)
            assert result["model_steps"] == StatisticsDelivery.expected_steps
            ((proof, stored),) = db.execute(
                "SELECT id,payload FROM company_agent.analysis_evidence WHERE owner=%s AND job=%s",
                (owner, job),
            ).fetchall()
            evidence = json.loads(stored)
            assert (
                evidence["algorithm"] == "constant_numeric_v1"
                and evidence["result"]["sum"] == 30
                and evidence["result"]["count"] == 2
            )
            assert evidence["source"] == {
                "root": "uploads",
                "path": RANGE["path"],
                "sha256": sha256(original).hexdigest(),
            }
            (validation,) = result["delivery_validation"]
            assert validation["valid"] and proof in validation["evidence_ids"], (
                validation
            )
            ((ident, digest),) = db.execute(
                "SELECT id,sha FROM company_agent.artifacts WHERE owner=%s AND job=%s AND lifecycle='final' AND name=%s",
                (owner, job, REPORT),
            ).fetchall()
            assert any(
                r["id"] == ident and r["sha256"] == digest
                for r in result["artifact_review"]["read_by_reviewer"]
            )
            url = "/agents/artifacts/" + ident
            assert ident in answer.text and client.get(
                url, headers=other
            ).status_code in (403, 404)
            download = client.get(url, headers=who)
            assert (
                download.is_success and sha256(download.content).hexdigest() == digest
            )
            assert "Sum: 30" in [
                p.text for p in Document(BytesIO(download.content)).paragraphs
            ]
            assert (
                client.post("/api/chat/completions", headers=who, json=turn).status_code
                == 409
            )
        print(
            "Stock WebUI analysed the owned workbook, rejected invented evidence, validated the reported sum and delivered the reviewed Word file.",
            flush=True,
        )
