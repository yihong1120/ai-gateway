"""Adapt the Rust owner/chat-bound continuation ledger to the WebUI Pipe contract."""

from functools import lru_cache
import json

from examples.official_document_workflow.application.pending import (
    FINGERPRINT,
    TTL,
    PendingClarification,
)
from examples.official_document_workflow.infrastructure.storage.pending import (
    PAYLOAD,
    PostgresClarifications,
)
from examples.official_document_workflow.runtime import current_resources


@lru_cache(maxsize=4)
def connection(store, dsn, schema, key):
    return store(dsn, schema, key)


class NativeClarifications(PostgresClarifications):
    def __init__(self, store):
        super().__init__()
        self.store = store
        from native_receipts import NativeOutputReceipts

        self.outputs = NativeOutputReceipts(lambda: self.ledger)

    @property
    def ledger(self):
        resources = current_resources()
        backend = resources.store
        return connection(
            self.store, backend.dsn, backend.schema, str(resources.settings.key)
        )

    @staticmethod
    def record(scope, raw):
        if raw is None:
            return None
        row = json.loads(raw)
        if (row["owner"], row["chat"]) != (scope.user_id, scope.chat_id):
            raise ValueError("公文待確認紀錄擁有人不符。")
        return PendingClarification(
            scope,
            row["fingerprint"],
            PAYLOAD.validate_json(json.dumps(row["payload"])),
            row["created_at"],
            row["expires_at"],
            row["generation"],
        )

    def get(self, scope):
        return self.record(scope, self.ledger.get(scope.user_id, scope.chat_id, False))

    def review(self, scope):
        return self.record(scope, self.ledger.get(scope.user_id, scope.chat_id, True))

    def put(self, scope, *, attachment_fingerprint, payload, ttl_seconds):
        fingerprint = FINGERPRINT.validate_python(attachment_fingerprint)
        ttl = TTL.validate_python(ttl_seconds)
        raw = PAYLOAD.dump_json(payload).decode()
        return self.record(
            scope, self.ledger.put(scope.user_id, scope.chat_id, fingerprint, raw, ttl)
        )

    def claim(self, scope, *, attachment_fingerprint, expected_generation=None):
        fingerprint = FINGERPRINT.validate_python(attachment_fingerprint)
        row = self.ledger.claim(
            scope.user_id, scope.chat_id, fingerprint, expected_generation
        )
        return self.record(scope, row)

    def advance(self, record, payload):
        return self.ledger.advance(
            record.scope.user_id,
            record.scope.chat_id,
            record.generation,
            PAYLOAD.dump_json(payload).decode(),
        )

    def finalize(self, record):
        return self.ledger.finalize(
            record.scope.user_id, record.scope.chat_id, record.generation
        )

    def discard(self, scope, *, expected_generation=None):
        return self.ledger.discard(scope.user_id, scope.chat_id, expected_generation)
