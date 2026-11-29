"""Configured mounted folders and explicit publication through the normal WebUI and approval endpoint."""

import json
import time
from pathlib import Path

from native_document_jobs import chat_turn
from native_revision_jobs import finish


class FolderPublication:
    expected_steps = 43

    def __init__(self):
        self.attempts = 0
        self.ident = None

    @staticmethod
    def wait_for_configuration(env, browser):
        path = Path(env["DATA_DIR"]) / "folder-acl-ready"
        deadline = time.monotonic() + 100
        while not path.exists():
            assert browser.poll() is None and time.monotonic() < deadline
            time.sleep(0.05)

    def model_step(self, payload):
        self.attempts += 1
        n = (self.attempts - 1) % 15 + 1 if self.attempts <= 30 else self.attempts - 34
        choice = "approved" if self.attempts <= 15 else "rejected" if self.attempts <= 30 else "revoked"
        text = "Pier 17 inspection verified"
        name = f"{choice}.txt"
        history = payload["messages"]
        last = next((json.loads(v["content"]) for v in reversed(history) if v["role"] == "tool"), {})
        offered = {t["function"]["name"] for t in payload["tools"]}
        assert payload["user"] == "native-subject"
        assert '"name":"project"' in history[0]["content"] and '"name":"hidden"' not in history[0]["content"]
        if 31 <= self.attempts <= 34:
            if self.attempts == 31:
                return "delegate_knowledge", {"task": "Read the named file in project."}
            if self.attempts == 32:
                return "read_file", {"root": "project", "path": "source.txt"}
            if self.attempts == 33:
                assert last["blocks"][1]["text"] == text
                return finish("complete_assignment", [])
            return finish("complete_job", [])
        if n == 1:
            tool, args = "plan_delivery", {"files": [{"name": name, "texts": [{"text": text}]}]}
        elif n == 2:
            tool, args = "delegate_knowledge", {"task": "Search and read the inspection record in project."}
        elif n == 3:
            tool, args = "search_files", {"root": "project", "query": "PIER 17", "mode": "content"}
        elif n == 4:
            hits = last["matches"]
            assert any(
                v["path"] == "source.txt" and v["location"] == "line:2" and "Pier 17" in v["snippet"] for v in hits
            ), last
            tool, args = "read_file", {"root": "project", "path": "source.txt"}
        elif n == 5:
            assert last["blocks"][1]["text"] == text
            tool, args = finish("complete_assignment", [])
        elif n == 6:
            tool, args = "delegate_document", {
                "task": "Read the source, create the text draft and request publication.",
                "work_key": "published",
                "outputs": [name],
            }
        elif n == 7:
            tool, args = "create_text", {"name": name, "content": text}
        elif n == 8:
            self.ident = last["id"]
            tool, args = "propose_publish", {"artifact_id": self.ident, "root": "readonly", "path": name}
        elif n == 9:
            assert last["status"] == "error"
            tool, args = "propose_publish", {"artifact_id": self.ident, "root": "project", "path": name}
        elif n == 10:
            assert last["status"] == ("done" if choice == "approved" else "rejected"), last
            tool, args = finish("complete_assignment", [self.ident])
        elif n == 11:
            tool, args = "validate_delivery", {}
        elif n == 12:
            assert last["validations"][0]["valid"], last
            tool, args = "delegate_reviewer", {"task": "Check draft content.", "context": self.ident}
        elif n == 13:
            tool, args = "inspect_artifact", {"artifact_id": self.ident}
        elif n == 14:
            assert last["blocks"][0]["text"] == text, last
            tool, args = finish("complete_assignment", [self.ident])
        else:
            tool, args = finish("complete_job", [self.ident])
        assert tool in offered, (n, tool, offered)
        return tool, args

    def exercise(self, db, owner, who, other, config):
        import httpx

        project = Path(config["DATA_DIR"]) / "mounted-project"
        project.mkdir()
        (project / "source.txt").write_text("Status\nPier 17 inspection verified\n")
        acl = Path(config["COMPANY_AGENT_CONFIG"])
        cfg = json.loads(acl.read_text())
        cfg["roots"] = [
            {
                "name": name,
                "path": str(project),
                "model_access": True,
                "readers": [owner] if name != "hidden" else ["unrelated-owner"],
                "writers": [owner] if name != "readonly" else [],
            }
            for name in ("project", "readonly", "hidden")
        ]
        acl.write_text(json.dumps(cfg))
        (Path(config["DATA_DIR"]) / "folder-acl-ready").touch()
        # Only submit after the normal native delegated worker has acquired its advertised PG lease.
        from hashlib import sha256

        lease = sha256(b"company_agent:native_worker:delegated_bound_office_v3").digest()[:8]
        for _ in range(500):
            if db.execute(
                "SELECT EXISTS(SELECT FROM pg_locks WHERE locktype='advisory' AND granted AND classid::bigint=%s AND objid::bigint=%s AND objsubid=1)",
                (int.from_bytes(lease[:4], "big"), int.from_bytes(lease[4:], "big")),
            ).fetchone()[0]:
                break
            time.sleep(0.02)
        else:
            raise AssertionError("native folder worker did not acquire its capability lease")
        headers = {"Origin": config["WEBUI_URL"], "X-Company-Action": "1"}
        with httpx.Client(base_url=config["WEBUI_URL"], trust_env=False, timeout=75) as c:
            for action, name in [("approve", "approved.txt"), ("reject", "rejected.txt"), ("approve", "revoked.txt")]:
                if name == "revoked.txt":
                    read = chat_turn(c, who, "company_work_assistant", "請讀取 project 中的 source.txt 並摘要。")
                    resp = c.post("/api/chat/completions", headers=who, json=read)
                    assert resp.is_success, (resp.status_code, resp.text[:450])
                    stored = db.execute(
                        "SELECT w.payload::jsonb->'mounted_roots',j.result::jsonb->'sources' FROM company_agent.web_jobs w JOIN company_agent.jobs j ON (w.owner,w.engine_job)=(j.owner,j.id) WHERE w.owner=%s AND w.chat=%s AND w.status='done'",
                        (owner, read["chat_id"]),
                    ).fetchone()
                    assert set(stored[0]) == {"project", "readonly"} and all(len(p) == 64 for p in stored[0].values())
                    assert stored[1][0]["root"] == "project" and stored[1][0]["path"] == "source.txt"
                turn = chat_turn(
                    c,
                    who,
                    "company_work_assistant",
                    f"讀取 source.txt 的檢查紀錄，製作 {name} 並存到 project 授權資料夾，等待我確認。",
                )
                reply = c.post("/api/chat/completions", headers=who, json=turn)
                assert reply.is_success, (reply.status_code, reply.text[:600])

                def state():
                    return db.execute(
                        "SELECT w.id,w.status,j.result::jsonb,j.id FROM company_agent.web_jobs w JOIN company_agent.jobs j ON (w.owner,w.engine_job)=(j.owner,j.id) WHERE w.owner=%s AND w.chat=%s AND w.request_id=%s",
                        (owner, turn["chat_id"], turn["id"]),
                    ).fetchone()

                row = state()
                assert row and row[1] == "awaiting_approval", row
                key, status, result, job = row
                overview = c.get(f"/agents/jobs/{key}", headers=who)
                assert overview.is_success and overview.json()["status"] == "awaiting_approval"
                proposal = overview.json()["proposals"][0]
                assert proposal == result["proposals"][0] and len(proposal["sha256"]) == 64
                assert c.get(f"/agents/jobs/{key}", headers=other).status_code in (403, 404)
                assert proposal["root"] == "project" and proposal["path"] == name
                assert not (project / name).exists()
                steps = lambda: db.execute(
                    "SELECT attempts FROM company_agent.model_attempts WHERE job=%s", (job,)
                ).fetchone()[0]
                assert steps() == 9
                path = f"/agents/jobs/{key}/resume"
                choice = {"decision": {"proposal_id": proposal["proposal_id"], "decision": action}}
                assert c.post(path, headers={**other, **headers}, json=choice).status_code in (400, 403, 404)
                assert (
                    c.post(
                        path,
                        headers={**who, **headers},
                        json={"decision": {"proposal_id": "stale", "decision": action}},
                    ).status_code
                    == 400
                )
                assert c.post(path, headers={**who, **headers}, json={}).status_code == 400
                assert not (project / name).exists() and steps() == 9
                if name == "revoked.txt":
                    cfg["roots"][0]["writers"] = []
                    acl.write_text(json.dumps(cfg))
                res = c.post(path, headers={**who, **headers}, json=choice)
                assert res.is_success, (res.status_code, res.text)
                for _ in range(250):
                    if state()[1] not in ("queued", "running"):
                        break
                    time.sleep(0.1)
                final = state()
                if name == "revoked.txt":
                    assert final[1] == "error" and steps() == 9 and not (project / name).exists(), final
                    continue
                assert final[1] == "done" and final[2]["model_steps"] == 15, final
                assert db.execute(
                    "SELECT status FROM company_agent.proposals WHERE owner=%s AND job=%s AND id=%s",
                    (owner, job, proposal["proposal_id"]),
                ).fetchone() == (("done" if action == "approve" else "rejected"),)
                if action == "approve":
                    assert (project / name).read_text() == "Pier 17 inspection verified"
                else:
                    assert not (project / name).exists()
        print(
            "Stock chat searched and read the configured owner folder, blocked read-only publication, waited for external owner confirmation, created exactly the approved file, retained the rejected draft and stopped after operator revocation without another model call.",
            flush=True,
        )
