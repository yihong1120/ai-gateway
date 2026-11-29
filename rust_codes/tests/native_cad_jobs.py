"""Create and edit verified engineering drawings through public stock WebUI."""
import json
from hashlib import sha256

from native_document_jobs import chat_turn, upload


def source_drawing():
    tags = [
        (0, "SECTION"), (2, "HEADER"), (9, "$ACADVER"), (1, "AC1032"), (0, "ENDSEC"),
        (0, "SECTION"), (2, "ENTITIES"), (0, "TEXT"), (5, "A1"), (100, "AcDbEntity"),
        (8, "0"), (100, "AcDbText"), (10, "10"), (20, "15"), (30, "0"), (40, "2"),
        (1, "Entrance A"), (0, "ENDSEC"), (0, "EOF"),
    ]
    return "".join(f"{code}\r\n{text}\r\n" for code, text in tags).encode()


class CadDelivery:
    expected_steps = 13

    def __init__(self):
        self.attempts = 0
        self.ids = []
        self.handle = None

    def model_step(self, payload):
        assert payload["user"] == "native-subject"
        self.attempts += 1
        n = self.attempts
        results = [json.loads(m["content"]) for m in payload["messages"] if m["role"] == "tool"]
        names = ["new.dxf", "corrected.dxf"]
        if n == 1:
            tool, args = "plan_delivery", {"files": [{"name": name} for name in names]}
        elif n == 2:
            tool, args = "delegate_engineering", {"task":"Create the new geometry, then correct the label on the supplied drawing.","work_key":"cad","outputs":names}
        elif n == 3:
            tool, args = "create_cad", {"name":names[0],"units":"mm","entities":[{"kind":"line","point":[0,0],"end":[4,5]},{"kind":"circle","point":[0,0],"radius":2}]}
        elif n == 4:
            self.ids.append(results[-1]["id"])
            tool, args = "read_cad", {"root":"uploads","path":"input_1.dxf","view":"texts"}
        elif n in (5, 6):
            if n == 5:
                assert results[-1]["sha256"] == sha256(source_drawing()).hexdigest()
                self.handle = results[-1]["rows"][0]["handle"]
            else:
                assert results[-1]["status"] == "error"
            tool, args = "edit_cad_text", {"root":"uploads","path":"input_1.dxf","name":names[1],"handle":self.handle,"sha256":sha256(source_drawing()).hexdigest(),"expected":"incorrect" if n==5 else "Entrance A","replacement":"Entrance B"}
        elif n == 7:
            self.ids.append(results[-1]["id"])
            tool, args = "complete_assignment", {"outcome":"completed","summary":"兩份圖面已產生。","artifact_ids":self.ids}
        elif n == 8:
            tool, args = "validate_delivery", {}
        elif n == 9:
            checks = results[-1]["validations"]
            assert len(checks)==2 and all(r["valid"] for r in checks)
            tool, args = "delegate_reviewer", {"task":"Review the two drawings","context":json.dumps(self.ids)}
        elif n in (10,11):
            if n == 11:
                assert results[-1]["entity_types"] == {"LINE":1,"CIRCLE":1}
            tool, args = "inspect_artifact", {"artifact_id": self.ids[n-10]}
        elif n == 12:
            assert "Entrance B" in str(results[-1]["blocks"]) and "Entrance A" not in str(results[-1]["blocks"])
            tool, args = "complete_assignment", {"outcome":"completed","summary":"已審核新圖與指定標示。","artifact_ids":self.ids}
        else:
            assert n==13
            tool, args = "complete_job", {"outcome":"completed","summary":"兩份已審核的 DXF 已交付。","artifact_ids":self.ids}
        assert tool in [t["function"]["name"] for t in payload["tools"]], (n, tool)
        return tool, args

    @classmethod
    def exercise(cls,db,owner,who,other,config):
        import httpx

        original=source_drawing()
        with httpx.Client(base_url=config["WEBUI_URL"],trust_env=False,timeout=90) as client:
            attached=upload(client, who, "site.dxf", original, "application/dxf")
            turn=chat_turn(client, who,"company_work_assistant","請建立 new.dxf，畫一條從 (0,0) 至 (4,5) 的線及半徑 2 的圓，單位 mm。請讀取 site.dxf，用 edit_cad_text 更換 Entrance A 為 Entrance B，另存 corrected.dxf。",[attached])
            end=client.post("/api/chat/completions",headers=who,json=turn)
            assert end.is_success,(end.status_code,end.text[:1000])
            state,result,job,final=db.execute("SELECT w.status,j.result,j.id,j.delivery_finalized FROM company_agent.web_jobs w JOIN company_agent.jobs j ON (j.id,j.owner)=(w.engine_job,w.owner) WHERE w.owner=%s AND w.chat=%s AND w.request_id=%s",(owner,turn["chat_id"],turn["id"])).fetchone()
            assert state=="done" and final,(state,result)
            result=json.loads(result)
            assert result["model_steps"]==cls.expected_steps and len(result["artifact_review"]["read_by_reviewer"])==2
            rows=db.execute("SELECT id,name,sha,lifecycle FROM company_agent.artifacts WHERE owner=%s AND job=%s ORDER BY name",(owner,job)).fetchall()
            assert len(rows)==2
            for ident,name,sha,lifecycle in rows:
                path=f"/agents/artifacts/{ident}";response=client.get(path,headers=who);response.raise_for_status()
                assert lifecycle=="final" and sha256(response.content).hexdigest()==sha
                if name=="corrected.dxf":
                    assert response.content==original.replace(b"Entrance A",b"Entrance B")
                else:
                    assert name=="new.dxf" and b"AC1032" in response.content
                assert client.get(path,headers=other).status_code in (403,404)
            assert client.get(f"/api/v1/files/{attached['id']}/content",headers=who).content==original
            assert client.post("/api/chat/completions",headers=who,json=turn).status_code==409
        print("Stock WebUI created new DXF geometry and an exact label revision, rejected a stale original label, and delivered both independently reviewed drawings.",flush=True)
