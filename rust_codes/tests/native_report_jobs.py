"""Generate an actual calculated spreadsheet report through the stock chat interface."""

import json
from io import BytesIO

from native_document_jobs import chat_turn
from native_revision_jobs import finish


class CalculatedReport:
    expected_steps = 10

    def __init__(self):
        self.attempts = 0

    def model_step(self, payload):
        self.attempts += 1
        n = self.attempts
        outputs = [json.loads(m["content"]) for m in payload["messages"] if m["role"] == "tool"]
        assert payload["user"] == "native-subject"
        if n == 1:
            tool, args = "plan_delivery", {
                "files": [
                    {
                        "name": "survey.xlsx",
                        "sheet_names": ["Survey"],
                        "cells": [{"sheet": "Survey", "cell": "B4", "formula": True, "expected": "=SUM(B2:B3)"}],
                    }
                ]
            }
        elif n == 2:
            tool, args = "delegate_data", {"task": "Create the calculated workbook.", "outputs": ["survey.xlsx"]}
        elif n == 3:
            tool, args = "create_spreadsheet_report", {
                "name": "survey.xlsx",
                "sheets": [
                    {"name": "Survey", "rows": [["Location", "Tests"], ["Pier A", 12], ["Pier B", 18], ["Total", None]]}
                ],
                "formulas": [{"sheet": "Survey", "cell": "B4", "formula": "=SUM(B2:B3)"}],
                "charts": [
                    {
                        "sheet": "Survey",
                        "kind": "bar",
                        "title": "Tests",
                        "category_column": 1,
                        "value_column": 2,
                        "start_row": 2,
                        "end_row": 3,
                        "anchor": "E2",
                    }
                ],
            }
        elif n == 4:
            assert outputs[-1]["chart_count"] == 1 and outputs[-1]["formula_results"][0]["value"] == 30, outputs[-1]
            self.artifact = outputs[-1]["id"]
            tool, args = finish("complete_assignment", [self.artifact])
        elif n == 5:
            tool, args = "validate_delivery", {}
        elif n == 6:
            assert outputs[-1]["validations"][0]["checks"][0]["formula"] == "=SUM(B2:B3)"
            tool, args = "delegate_reviewer", {
                "task": "Read the workbook and check the total.",
                "context": self.artifact,
            }
        elif n == 7:
            tool, args = "inspect_artifact", {"artifact_id": self.artifact}
        elif n == 8:
            assert outputs[-1]["spreadsheet"]["rows"][3]["cells"][1]["value"] == 30
            tool, args = finish("complete_assignment", [self.artifact])
        elif n == 9:
            tool, args = finish("complete_job", ["wrong-file-id"])
        else:
            assert n == self.expected_steps and outputs[-1]["status"] == "error", outputs[-1:]
            tool, args = finish("complete_job", [self.artifact])
        assert tool in [t["function"]["name"] for t in payload["tools"]]
        return tool, args

    @staticmethod
    def exercise(db, owner, who, other, config):
        import httpx
        from openpyxl import load_workbook

        with httpx.Client(base_url=config["WEBUI_URL"], trust_env=False, timeout=75) as c:
            turn = chat_turn(c, who, "company_work_assistant", "請建立 survey.xlsx，包含可計算的總和與長條圖。")
            reply = c.post("/api/chat/completions", headers=who, json=turn)
            assert reply.is_success, (reply.status_code, reply.text[:450])
            dest = db.execute(
                "SELECT a.id,j.result FROM company_agent.web_jobs w JOIN company_agent.jobs j "
                "ON (w.owner,w.engine_job)=(j.owner,j.id) JOIN company_agent.artifacts a "
                "ON (a.owner,a.job)=(j.owner,j.id) WHERE w.owner=%s AND w.chat=%s AND w.status='done' "
                "AND j.delivery_finalized AND a.lifecycle='final'",
                (owner, turn["chat_id"]),
            ).fetchone()
            assert dest and json.loads(dest[1])["model_steps"] == CalculatedReport.expected_steps
            path = f"/agents/artifacts/{dest[0]}"
            fetched = c.get(path, headers=who)
            assert fetched.is_success and c.get(path, headers=other).status_code in (403, 404)
            book = load_workbook(BytesIO(fetched.content), data_only=False)
            assert book["Survey"]["B4"].value == "=SUM(B2:B3)" and len(book["Survey"]._charts) == 1
            assert load_workbook(BytesIO(fetched.content), data_only=True)["Survey"]["B4"].value == 30
            print("Stock WebUI delivered a verified formula, its calculated value and an Excel chart.", flush=True)
