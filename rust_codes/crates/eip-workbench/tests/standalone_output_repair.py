"""Exercise leased, read-only repair against the running disposable standalone HTTP fixture."""

from hashlib import sha256
import json
from pathlib import Path
import subprocess
import time
from uuid import uuid4

from cryptography.fernet import Fernet
from psycopg.types.json import Json


def check(db, env, owner, get):
    assert env["EIP_DB_SCHEMA"] == "eip_native_fixture"
    assert env["COMPANY_AGENT_DB_SCHEMA"] == "company_agent_standalone"
    uploads = Path(env["DATA_DIR"]) / "uploads"
    cipher = Fernet(Path(env["EIP_AUTOMATION_KEY_FILE"]).read_bytes())
    workspace = Path(__file__).resolve().parents[3]
    subprocess.run([workspace / "target/debug/workflow-schema","agent","upgrade"],
                   env=env,check=True)
    job = str(uuid4())
    db.execute(
        """INSERT INTO company_agent_standalone.web_jobs
        (id,owner,subject,chat,request_id,request_hash,status,payload,progress,created,kind)
        VALUES(%s,%s,'fixture','repair-chat',%s,'fixture','done','{}','',1,'document')""",
        (job, owner, job),
    )
    revision = db.execute(
        "SELECT chat_version FROM company_agent_standalone.web_jobs WHERE id=%s", (job,)
    ).fetchone()[0]

    def seed(state="unknown", *, write=False, register=False, legacy=False, valid=True,
             foreign=False, outside=False):
        rid = str(uuid4())
        path = uploads / (f"{uuid4()}_report.pdf" if legacy else rid)
        if outside:
            path = uploads.parent / rid
        data = b"verified synthetic output"
        digest = sha256(data).hexdigest()
        target_job = str(uuid4()) if foreign else job
        if write:
            path.write_bytes(data if valid else b"wrong bytes")
        meta = {"name": "report.pdf", "size": len(data), "file_hash": digest,
                "data": {"generated_by": "official_document_processor_pipe",
                         "kind": "document_pdf", "source_file_id": "fixture-source",
                         "output_job_id": target_job}}
        if register:
            db.execute(
                """INSERT INTO file(id,user_id,filename,path,data,meta,created_at,updated_at)
                VALUES(%s,%s,'report.pdf',%s,'{}',%s,1,1)""",
                (rid, owner, str(path), Json(meta)),
            )
        receipt = {"owner": owner, "value": {"name": "report.pdf", "job": target_job,
                   "kind": "document_pdf", "source": "fixture-source", "size": len(data),
                   "sha256": digest, "path": str(path) if state=="delete_unknown" else None}}
        db.execute(
            """INSERT INTO eip_native_fixture.clarification_outputs
            (id,owner,state,payload,updated,kind,job_id,projection_pending)
            VALUES(%s,%s,%s,%s,1,'document_pdf',%s,%s)""",
            (rid,owner,state,cipher.encrypt(json.dumps(receipt).encode()),target_job,state=="stored"),
        )
        return rid

    normal = seed(write=True, register=True)
    legacy = seed(write=True, register=True, legacy=True)
    foreign = seed("stored", foreign=True)
    removed = seed("delete_unknown")
    residual = seed("delete_unknown", write=True)
    uncertain = seed()
    mismatch = seed(write=True, register=True, valid=False)
    unavailable = seed("delete_unknown", outside=True)
    unsent = seed("not_written")
    ids = [normal, legacy, foreign, removed, residual, uncertain, mismatch, unavailable, unsent]
    deadline = time.monotonic() + 55
    while True:
        results = {i: (state, pending, outcome, stop, attempts) for i,state,pending,outcome,stop,attempts in db.execute(
            """SELECT id,state,projection_pending,review_outcome,review_required,review_failures
            FROM eip_native_fixture.clarification_outputs WHERE id=ANY(%s)""",(ids,)
        )}
        if (results[normal][:3] == ("stored",False,"verified")
                and results[legacy][:3] == ("stored",False,"verified")
                and results[removed][:3] == ("deleted",False,"deleted")
                and results[residual][2] == "residual"
                and results[uncertain][2] == "not_found"
                and results[unavailable][2] == "unavailable"
                and results[mismatch][3] and results[foreign][4] > 0):
            break
        assert time.monotonic() < deadline, results
        time.sleep(0.3)
    assert results[foreign][1] and results[foreign][0] == "stored"
    assert results[uncertain][0] == "unknown" and results[mismatch][0] == "unknown"
    assert results[unavailable][0] == results[residual][0] == "delete_unknown"
    assert results[unsent] == ("not_written", False, None, False, 0)
    assert (uploads / residual).is_file()
    assert db.execute(
        "SELECT chat_version FROM company_agent_standalone.web_jobs WHERE id=%s AND owner=%s",
        (job,owner)
    ).fetchone()[0] == revision + 3
    assert get("health","admin").json()["workers"]["outputs"]["successes"] > 0
