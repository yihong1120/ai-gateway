"""Exact Word source edit, reviewed version correction and private immutable history."""

import json
from hashlib import sha256
from io import BytesIO
from zipfile import ZipFile

from native_document_jobs import chat_turn, upload

SOURCE = "Inspection pending"
FIRST = "Inspection draft"
FINAL = "Inspection accepted"
FILENAME = "review.docx"


def finish(tool, ids):
    return tool, {
        "outcome": "completed",
        "summary": "Revision checked.",
        "artifact_ids": ids,
    }


def exact(args, result, old, new):
    (run,) = [
        r
        for block in result["blocks"]
        for r in block.get("runs", [])
        if r["text"] == old
    ]
    return {
        **args,
        "sha256": result["sha256"],
        "location": run["location"],
        "expected": old,
        "replacement": new,
        "name": FILENAME,
    }


class WordRevision:
    expected_steps = 18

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
                "plan_delivery",
                {"files": [{"name": FILENAME, "texts": [{"text": FINAL}]}]},
            )
        elif n == 2:
            tool, args = (
                "delegate_document",
                {
                    "task": "Edit the existing inspection status to draft.",
                    "work_key": "first",
                    "outputs": [FILENAME],
                },
            )
        elif n == 3:
            tool, args = "read_file", {"root": "uploads", "path": "input_1.docx"}
        elif n == 4:
            tool, args = (
                "edit_text_run",
                exact({"root": "uploads", "path": "input_1.docx"}, last, SOURCE, FIRST),
            )
        elif n in (5, 12):
            assert last["name"] == FILENAME, last
            if n == 5:
                self.old = last
            else:
                self.new = last
                assert (
                    self.new["supersedes"] == self.old["id"]
                    and self.new["sha256"] != self.old["sha256"]
                )
            tool, args = finish("complete_assignment", [last["id"]])
        elif n in (6, 15):
            if n == 6:
                self.first_assignment = last["assignment_id"]
            else:
                assert last["status"] == "error", last
            key = self.old["id"] if n == 6 else self.new["id"]
            tool, args = (
                "delegate_reviewer",
                {"task": "Read this version and report its status.", "context": key},
            )
        elif n in (7, 10, 16):
            key = self.new["id"] if n == 16 else self.old["id"]
            tool, args = "inspect_artifact", {"artifact_id": key}
        elif n in (8, 17):
            artifact, target = (self.old, FIRST) if n == 8 else (self.new, FINAL)
            assert any(
                target == r["text"] for b in last["blocks"] for r in b.get("runs", [])
            )
            assert last["sha256"] == artifact["sha256"]
            tool, args = finish("complete_assignment", [artifact["id"]])
        elif n == 9:
            tool, args = (
                "delegate_document",
                {
                    "task": "Correct the reviewed draft to accepted.",
                    "context": self.old["id"],
                    "work_key": "corrected",
                    "revises_assignments": [self.first_assignment],
                    "outputs": [FILENAME],
                },
            )
        elif n == 11:
            tool, args = (
                "edit_artifact_text_run",
                exact({"artifact_id": self.old["id"]}, last, FIRST, FINAL),
            )
        elif n == 13:
            tool, args = "validate_delivery", {}
        else:
            assert n in (14, 18)
            if n == 14:
                (check,) = last["validations"]
                assert check["valid"] and check["sha256"] == self.new["sha256"]
            tool, args = finish("complete_job", [self.new["id"]])
        assert tool in [t["function"]["name"] for t in payload["tools"]], (n, tool)
        return tool, args

    @staticmethod
    def exercise(db, owner, who, other, config):
        import httpx
        from docx import Document

        source = Document()
        source.add_paragraph().add_run(SOURCE).bold = True
        source.sections[0].header.paragraphs[0].text = "Survey department"
        data = BytesIO()
        source.save(data)
        original = data.getvalue()
        with httpx.Client(
            base_url=config["WEBUI_URL"], trust_env=False, timeout=80
        ) as client:
            owned = upload(
                client,
                who,
                "inspection.docx",
                original,
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            )
            turn = chat_turn(
                client,
                who,
                "company_work_assistant",
                "請讀取 inspection.docx 原有狀態，另存 review.docx。先修改為 Inspection draft 並審閱，再將同一份草稿修訂為 Inspection accepted 並重新審閱。",
                [owned],
            )
            answer = client.post("/api/chat/completions", headers=who, json=turn)
            assert answer.is_success, (answer.status_code, answer.text[:500])
            job, public_id, status, result = db.execute(
                "SELECT j.id,w.id,w.status,j.result FROM company_agent.web_jobs w JOIN company_agent.jobs j ON (j.id,j.owner)=(w.engine_job,w.owner) "
                "WHERE w.owner=%s AND w.chat=%s AND w.request_id=%s",
                (owner, turn["chat_id"], turn["id"]),
            ).fetchone()
            assert status == "done", (status, answer.text[:550], result[:500])
            result = json.loads(result)
            assert result["model_steps"] == WordRevision.expected_steps
            versions = db.execute(
                "SELECT id,sha,lifecycle,superseded_by FROM company_agent.artifacts WHERE job=%s AND owner=%s AND name=%s ORDER BY lifecycle",
                (job, owner, FILENAME),
            ).fetchall()
            assert len(versions) == 2 and [v[2] for v in versions] == [
                "final",
                "superseded",
            ]
            current, old = versions
            route = f"/agents/jobs/{public_id}"
            assert client.get(route, headers=other).status_code in (403, 404)
            detail = client.get(route, headers=who)
            detail.raise_for_status()
            f, = detail.json()["files"]
            h, = detail.json()["artifact_history"]
            assert f["id"] == current[0] and h["id"] == old[0] and h["superseded_by"] == f["id"]
            assert (
                old[3] == current[0]
                and current[0] in answer.text
                and old[0] not in answer.text
            )
            assert any(
                s["id"] == current[0] and s["sha256"] == current[1]
                for s in result["artifact_review"]["read_by_reviewer"]
            )
            assert (
                client.get(f"/api/v1/files/{owned['id']}/content", headers=who).content
                == original
            )
            for (key, digest, _, _), expected in zip(versions, (FINAL, FIRST)):
                url = "/agents/artifacts/" + key
                assert client.get(url, headers=other).status_code in (403, 404)
                response = client.get(url, headers=who)
                assert (
                    response.is_success
                    and sha256(response.content).hexdigest() == digest
                )
                parsed = Document(BytesIO(response.content))
                assert (
                    parsed.paragraphs[0].runs[0].text == expected
                    and parsed.paragraphs[0].runs[0].bold
                )
                with (
                    ZipFile(BytesIO(original)) as before,
                    ZipFile(BytesIO(response.content)) as after,
                ):
                    assert before.read("word/header1.xml") == after.read(
                        "word/header1.xml"
                    )
            assert (
                client.post("/api/chat/completions", headers=who, json=turn).status_code
                == 409
            )
        print(
            "Stock WebUI retained the original, superseded the scoped Word draft, required review of its corrected bytes and delivered its current version.",
            flush=True,
        )
