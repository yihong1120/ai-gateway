"""Exercise concurrent named NAS reads through the ordinary stock WebUI chat endpoint."""

import re
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path
from threading import Lock
from urllib.parse import urlsplit
from uuid import uuid4

from native_bound_jobs import (
    PRESENTATION,
    SECOND_SLIDE,
    SLIDE_TEXT,
    NasPresentation,
    make_nas_certificates,
)
from native_document_jobs import chat_turn, continue_turn, make_pdf

PDF = "鋼筋進料單.pdf"
PDF_TEXT = "Lot P7 contains 36 reinforcement bars."


class NasSessions:
    """A DSM account which permits one active cookie and revokes it on logout."""

    def __init__(self):
        self.lock = Lock()
        self.cookie = None
        self.failures = []

    def require(self, condition, failure):
        if not condition:
            self.failures.append(failure)
            raise AssertionError(failure)

    def login(self):
        with self.lock:
            self.require(
                self.cookie is None, "overlapping logins for the same NAS account"
            )
            sid = uuid4().hex
            self.cookie = "id=" + sid
            return sid

    def check(self, cookie):
        with self.lock:
            self.require(
                cookie and cookie == self.cookie,
                "NAS session was revoked during a read",
            )

    def logout(self, cookie):
        with self.lock:
            self.require(
                cookie and cookie == self.cookie, "an expired NAS session logged out"
            )
            self.cookie = None


def until(check, seconds, failure):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if result := check():
            return result
        time.sleep(0.1)
    raise AssertionError(failure)


class ParallelNasReads:
    expected_steps = 9

    def __init__(self):
        self.deck = NasPresentation()
        self.pdf_steps = 0

    @property
    def attempts(self):
        return self.deck.attempts + self.pdf_steps

    def model_step(self, payload):
        first = next(m["content"] for m in payload["messages"] if m["role"] == "user")
        if PDF + "內容是啥" not in first:
            assert PRESENTATION in first, first
            return self.deck.model_step(payload)
        self.pdf_steps += 1
        if self.pdf_steps == 1:
            until(
                (self.private / "release-pdf").exists,
                12,
                "browser did not release the PDF",
            )
            return "delegate_knowledge", {"task": f"請讀取 {PDF} 並說明內容。"}
        if self.pdf_steps == 2:
            (root,) = set(
                re.findall(
                    r"nas_[0-9a-f]{8}_[0-9a-f]{16}", payload["messages"][0]["content"]
                )
            )
            return "read_file", {"root": root, "path": PDF, "start": 0, "limit": 1}
        assert PDF_TEXT in payload["messages"][-1]["content"]
        assert self.pdf_steps in (3, 4), self.pdf_steps
        name = "complete_assignment" if self.pdf_steps == 3 else "complete_job"
        return name, {"outcome": "completed", "summary": PDF_TEXT, "artifact_ids": []}

    @contextmanager
    def worker_fixture(self, worker, environment):
        private = Path(environment["DATA_DIR"]).parent / "private"
        self.private = private
        ca = make_nas_certificates(private)
        slides = private / "fixture.pptx"
        pdf = private / "fixture.pdf"
        NasPresentation.make_presentation(slides)
        pdf.write_bytes(make_pdf([[PDF_TEXT]]))
        with NasPresentation.serve_nas(private, 0, slides) as nas:
            nas.sessions = NasSessions()
            nas.files["/home/" + PDF] = pdf
            nas.at_halfway = lambda: until(
                (private / "release-slides").exists,
                25,
                "second read did not finish before the PPTX resumed",
            )
            for env in (worker, environment):
                env.update(
                    COMPANY_AGENT_NAS_URL=f"https://127.0.0.1:{nas.server_port}",
                    SSL_CERT_FILE=str(ca),
                )
            yield
            assert not nas.sessions.failures and nas.sessions.cookie is None, (
                nas.sessions.failures
            )
            assert nas.downloads == ["/home/" + PRESENTATION, "/home/" + PDF], (
                nas.downloads
            )
            assert nas.range_reads == ["/home/" + PRESENTATION], nas.range_reads

    def exercise(self, db, owner, who, other, config):
        import httpx

        private = Path(config["DATA_DIR"]).parent / "private"
        slides_path = private / "fixture.pptx"
        port = urlsplit(config["COMPANY_AGENT_NAS_URL"]).port
        model = "company_work_assistant"
        with (
            NasPresentation.serve_nas(private, port, slides_path),
            httpx.Client(
                base_url=config["WEBUI_URL"], headers=who, trust_env=False, timeout=55
            ) as client,
            ThreadPoolExecutor(max_workers=4) as requests,
        ):
            mutation = {"Origin": config["WEBUI_URL"], "X-Company-Action": "1"}
            grant = client.post(
                "/agents/nas/bind",
                headers=mutation,
                json={
                    "account": "fixture-nas",
                    "password": "fixture-password",
                    "consent": True,
                },
            )
            grant.raise_for_status()

            def submit(turn):
                return requests.submit(client.post, "/api/chat/completions", json=turn)

            def row(turn):
                return db.execute(
                    "SELECT id,status,progress FROM company_agent.web_jobs WHERE owner=%s AND chat=%s AND request_id=%s",
                    (owner, turn["chat_id"], turn["id"]),
                ).fetchone()

            def wait_state(turn, status):
                def matches():
                    current = row(turn)
                    return current if current and current[1] == status else None

                return until(matches, 7, f"job never reached {status}")

            slides = chat_turn(client, who, model, PRESENTATION + "內容是啥")
            first = submit(slides)
            try:
                until(
                    lambda: (r := row(slides)) and r[2] == "正在下載 NAS 簡報（50%）",
                    20,
                    "the large PPTX never reached the download gate",
                )
                dependent = continue_turn(
                    client, who, slides, "根據你剛剛讀的簡報，總結第二頁。"
                )
                waiting = client.post("/api/chat/completions", json=dependent)
                assert (
                    waiting.status_code == 409
                    and "引用的前一筆工作仍在處理" in waiting.text
                    and not row(dependent)
                ), (waiting.status_code, waiting.text[:500])
                pdf = continue_turn(client, who, slides, PDF + "內容是啥", sibling=True)
                reading = submit(pdf)
                wait_state(pdf, "running")
                duplicate = submit(pdf)
                third = chat_turn(client, who, model, "另一份進料單.pdf內容是啥")
                third_reply = submit(third)
                third_id = wait_state(third, "queued")[0]
                time.sleep(1.3)
                assert (
                    row(slides)[1] == row(pdf)[1] == "running"
                    and row(third)[1] == "queued"
                )
                cancelled = client.post(
                    f"/agents/jobs/{third_id}/cancel", headers=mutation, json={}
                )
                assert (
                    cancelled.is_success and cancelled.json()["status"] == "cancelled"
                ), cancelled.text[:300]
                third_reply.result(4)
                (private / "release-pdf").touch()
                quick = reading.result(timeout=12)
                assert quick.is_success and PDF_TEXT in quick.text, (
                    quick.status_code,
                    quick.text[:500],
                )
                assert row(slides)[1:] == ("running", "正在下載 NAS 簡報（50%）")
                assert row(pdf)[1] == "done"
                replay = duplicate.result(4)
                assert replay.is_success and PDF_TEXT in replay.text, (
                    replay.status_code,
                    replay.text[:500],
                )

                # An older write remains a barrier, including for a subsequent read in another chat.
                write = chat_turn(client, who, model, "請製作 report.docx。")
                pending_write = submit(write)
                write_id = wait_state(write, "queued")[0]
                later = chat_turn(client, who, model, PDF + "內容是啥")
                pending_read = submit(later)
                later_id = wait_state(later, "queued")[0]
                time.sleep(1.3)  # allow a full dispatcher poll with a spare slot
                assert row(write)[1] == row(later)[1] == "queued"
                for job in (later_id, write_id):
                    cancelled = client.post(
                        f"/agents/jobs/{job}/cancel", headers=mutation, json={}
                    )
                    assert (
                        cancelled.is_success
                        and cancelled.json()["status"] == "cancelled"
                    ), cancelled.text[:300]
                pending_write.result(4)
                pending_read.result(4)
            finally:
                (private / "release-pdf").touch()
                (private / "release-slides").touch()
            reply = first.result(20)
            assert (
                reply.is_success
                and SLIDE_TEXT in reply.text
                and SECOND_SLIDE in reply.text
            ), reply.text[:500]
            assert row(slides)[1] == "done"
            assert db.execute(
                "SELECT count(*) FROM company_agent.web_jobs WHERE owner=%s AND chat=%s",
                (owner, slides["chat_id"]),
            ).fetchone() == (2,)
        print(
            "Stock chat finished and replayed the second NAS read while the first download was held at 50%. "
            "A third independent read waited at the per-user limit, a dependent turn was blocked, "
            "and a queued write and later read stayed behind the active PPTX.",
            flush=True,
        )
