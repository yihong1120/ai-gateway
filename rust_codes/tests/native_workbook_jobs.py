"""Source-bound XLSX edit, typed comparison, cache invalidation and private delivery."""

import json
import re
from hashlib import sha256
from io import BytesIO
from zipfile import ZipFile

from native_document_jobs import chat_turn, upload
from native_revision_jobs import finish

ROOT = {"root": "uploads", "path": "input_1.xlsx"}
OUTPUT = "edited.xlsx"


class WorkbookEdit:
    expected_steps = 13

    def __init__(self):
        self.attempts = 0

    def model_step(self, payload):
        self.attempts += 1
        n = self.attempts
        results = [
            json.loads(m["content"]) for m in payload["messages"] if m["role"] == "tool"
        ]
        last = results[-1] if results else {}
        assert payload["user"] == "native-subject"
        if n == 1:
            tool, args = (
                "delegate_data",
                {
                    "task": "Read the existing Survey workbook before planning.",
                    "outputs": [],
                },
            )
        elif n == 2:
            tool, args = "read_spreadsheet", {**ROOT, "sheet": "Survey"}
        elif n == 3:
            self.source = {**ROOT, "sha256": last["sha256"]}
            tool, args = finish("complete_assignment", [])
            args["summary"] = "Read the original Survey workbook, SHA-256 " + self.source["sha256"]
        elif n == 4:
            assert self.source["sha256"] in json.dumps(results)
            tool, args = (
                "plan_delivery",
                {
                    "files": [
                        {
                            "name": OUTPUT,
                            "sheet_names": ["Survey", "Archive"],
                            "base_source": self.source,
                            "cells": [
                                {"sheet": "Survey", "cell": "B2", "expected": 17}
                            ],
                        }
                    ]
                },
            )
        elif n == 5:
            tool, args = (
                "delegate_data",
                {
                    "work_key": "edit_book",
                    "task": "Correct only B2 of the original.",
                    "context": json.dumps(self.source),
                    "outputs": [OUTPUT],
                },
            )
        elif n in (6, 7):
            if n == 7:
                assert last["status"] == "error", last
            expected = "12" if n == 6 else 12
            tool, args = (
                "edit_spreadsheet",
                {
                    **self.source,
                    "name": OUTPUT,
                    "changes": [
                        {
                            "sheet": "Survey",
                            "cell": "B2",
                            "expected": expected,
                            "value": 17,
                        }
                    ],
                },
            )
        elif n == 8:
            assert last["source"] == self.source and last["name"] == OUTPUT, last
            self.output = last["id"]
            tool, args = finish("complete_assignment", [self.output])
        elif n == 9:
            tool, args = "validate_delivery", {}
        elif n == 10:
            (check,) = last["validations"]
            assert check["valid"] and check["id"] == self.output and check["sha256"]
            tool, args = (
                "delegate_reviewer",
                {
                    "task": "Verify Survey B2 against the requested correction.",
                    "context": self.output,
                },
            )
        elif n == 11:
            tool, args = (
                "inspect_artifact",
                {"artifact_id": self.output, "sheet": "Survey"},
            )
        elif n == 12:
            assert last["spreadsheet"]["rows"][1]["cells"][1]["value"] == 17, last
            tool, args = finish("complete_assignment", [self.output])
        else:
            assert n == self.expected_steps
            tool, args = finish("complete_job", [self.output])
        assert tool in [t["function"]["name"] for t in payload["tools"]], (n, tool)
        return tool, args

    @staticmethod
    def exercise(db, owner, who, other, config):
        import httpx
        from openpyxl import Workbook, load_workbook

        book = Workbook()
        sheet = book.active
        sheet.title = "Survey"
        sheet.append(["Point", "Quantity"])
        sheet.append(["A", 12])
        sheet.append(["Double", "=B2*2"])
        sheet["B2"].number_format = "0.00"
        sheet.freeze_panes = "B2"
        book.create_sheet("Archive")["A1"] = "Survey history"
        raw, seeded = BytesIO(), BytesIO()
        book.save(raw)
        with ZipFile(raw) as source, ZipFile(seeded, "w") as prepared:
            for info in source.infolist():
                data = source.read(info)
                if info.filename == "xl/worksheets/sheet1.xml":
                    data, count = re.subn(
                        rb"(<f>B2\*2</f>)<v></v>", rb"\g<1><v>24</v>", data
                    )
                    assert count == 1
                prepared.writestr(info, data)
        original = seeded.getvalue()
        assert (
            load_workbook(BytesIO(original), data_only=True)["Survey"]["B3"].value == 24
        )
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
                "請讀取 survey.xlsx 原簿，以 edit_spreadsheet 將 Survey 的 B2 由數字 12 改為 17，另存 edited.xlsx。",
                [owned],
            )
            reply = client.post("/api/chat/completions", headers=who, json=turn)
            assert reply.is_success, (reply.status_code, reply.text[:450])
            job, status, data = db.execute(
                "SELECT j.id,w.status,j.result FROM company_agent.web_jobs w JOIN company_agent.jobs j ON (j.id,j.owner)=(w.engine_job,w.owner) WHERE w.owner=%s AND w.chat=%s",
                (owner, turn["chat_id"]),
            ).fetchone()
            assert status == "done", (status, data[:700], reply.text[:500])
            result = json.loads(data)
            assert result["model_steps"] == WorkbookEdit.expected_steps
            ((receipt,),) = db.execute(
                "SELECT result FROM company_agent.tool_receipts WHERE owner=%s AND job=%s AND name='edit_spreadsheet' AND result IS NOT NULL",
                (owner, job),
            ).fetchall()
            receipt = json.loads(receipt)
            assert receipt["source"] == {**ROOT, "sha256": sha256(original).hexdigest()}
            key, digest = receipt["id"], receipt["sha256"]
            assert any(
                r["sha256"] == digest and r["id"] == key
                for r in result["artifact_review"]["read_by_reviewer"]
            )
            assert any(
                r["sha256"] == digest and r["id"] == key and r["valid"]
                for r in result["delivery_validation"]
            )
            url = "/agents/artifacts/" + key
            assert url in reply.text and client.get(url, headers=other).status_code in (
                403,
                404,
            )
            output = client.get(url, headers=who)
            assert output.is_success and sha256(output.content).hexdigest() == digest
            revised = load_workbook(BytesIO(output.content))["Survey"]
            assert revised["B2"].value == 17 and revised["B2"].number_format == "0.00"
            assert revised.freeze_panes == "B2" and revised["B3"].value == "=B2*2"
            assert (
                load_workbook(BytesIO(output.content), data_only=True)["Survey"][
                    "B3"
                ].value
                is None
            )
            with (
                ZipFile(BytesIO(original)) as src,
                ZipFile(BytesIO(output.content)) as edited,
            ):
                for part in ["xl/worksheets/sheet2.xml", "xl/styles.xml"]:
                    assert src.read(part) == edited.read(part)
            assert (
                client.get(f"/api/v1/files/{owned['id']}/content", headers=who).content
                == original
            )
        print(
            "Stock WebUI rejected an incorrect cell type, edited the owned workbook, preserved its layout, cleared the obsolete formula cache and reviewed the private download.",
            flush=True,
        )
