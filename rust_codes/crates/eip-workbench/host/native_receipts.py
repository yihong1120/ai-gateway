"""Expose the native encrypted output journal through the WebUI storage contract."""

from dataclasses import asdict
import json

from examples.official_document_workflow.application.output_receipts import (
    OutputReceipt,
    ReviewClaim,
)
from examples.official_document_workflow.domain.documents import OutputUncertain


def receipt(value):
    return None if value is None else OutputReceipt(**value)


def claim(value):
    return (
        None if value is None else ReviewClaim(receipt(value["record"]), value["token"])
    )


class NativeOutputReceipts:
    def __init__(self, ledger):
        self.ledger = ledger

    def invoke(self, op, **values):
        try:
            return json.loads(
                self.ledger().receipt(
                    json.dumps({"op": op, **values}, ensure_ascii=False)
                )
            )
        except ValueError as exc:
            if str(exc) in {
                "固定輸出識別的內容已變更，未覆寫或重送。",
                "輸出大小與收條不符，需核對。",
                "輸出工作與收條不符，需核對。",
            }:
                raise OutputUncertain(str(exc)) from exc
            raise

    def get(self, key, owner):
        return receipt(self.invoke("get", id=key, owner=owner))

    def begin(
        self,
        key,
        owner,
        name,
        digest,
        source,
        *,
        kind="calendar_csv_pending_reminder",
        job=None,
        size=0,
    ):
        entry = OutputReceipt(
            key, owner, "writing", name, digest, source, kind, job, size
        )
        value, started = self.invoke("begin", record=asdict(entry))
        return receipt(value), started

    def mark(self, record, state):
        return receipt(self.invoke("mark", record=asdict(record), state=state))

    def list(self, owner, *, state=None, limit=50):
        if not 1 <= limit <= 100:
            raise ValueError("Invalid receipt selection.")
        return self.invoke("list", owner=owner, state=state, limit=limit)

    def review_status(self, record):
        return self.invoke("review_status", owner=record.owner, id=record.id)

    def reviews(self, key, owner, *, limit=50):
        if not 1 <= limit <= 100:
            raise ValueError("Invalid review limit.")
        return self.invoke("reviews", owner=owner, id=key, limit=limit)

    def record_review(self, record, *, actor, method, outcome, note="", proof=None):
        return self.invoke(
            "record_review",
            record=asdict(record),
            actor=actor,
            method=method,
            outcome=outcome,
            note=note,
            proof=proof or {},
        )

    def for_jobs(self, owner, jobs):
        if not jobs:
            return []
        return [
            receipt(v) for v in self.invoke("for_jobs", owner=owner, jobs=list(jobs))
        ]

    def request_delete(self, record, path):
        return receipt(self.invoke("request_delete", record=asdict(record), path=path))

    def finish_delete(self, record):
        return receipt(self.invoke("finish_delete", record=asdict(record)))

    def claim_reviews(self, limit=32):
        if type(limit) is not int or not 1 <= limit <= 100:
            raise ValueError("Output review batch must be 1–100.")
        return [claim(v) for v in self.invoke("claim_reviews", limit=limit)]

    def renew_review(self, claim):
        return self.invoke("renew_review", claim=asdict(claim))

    def resolve_review(self, current, state, *, verification=None):
        proof = (
            None
            if verification is None
            else {
                "outcome": verification.outcome,
                "reason": verification.reason,
                "proof": verification.proof,
            }
        )
        return claim(
            self.invoke(
                "resolve_review", claim=asdict(current), state=state, verification=proof
            )
        )

    def finish_review(self, claim, *, published=False):
        return self.invoke("finish_review", claim=asdict(claim), published=published)


def install(module):
    from examples.official_document_workflow.runtime import WorkflowResources
    from native_pending import connection

    if getattr(WorkflowResources, "_native_output_receipts", False):
        return

    @property
    def outputs(resources):
        with resources._lock:
            if not hasattr(resources, "_outputs"):

                def ledger():
                    backend = resources.store
                    return connection(
                        module.DocumentRepository,
                        backend.dsn,
                        backend.schema,
                        str(resources.settings.key),
                    )

                resources._outputs = NativeOutputReceipts(ledger)
            return resources._outputs

    WorkflowResources.outputs = outputs
    WorkflowResources._native_output_receipts = True
