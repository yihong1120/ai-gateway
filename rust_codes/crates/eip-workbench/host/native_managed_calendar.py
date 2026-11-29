"""Use the native v12 event-provenance ledger for the bound workflow store."""

import json
from datetime import datetime


def install(engine):
    from native_pending import connection

    from examples.official_document_workflow.infrastructure.storage import (
        calendar_managed,
    )
    from examples.official_document_workflow.runtime import current_resources

    original = calendar_managed.ManagedCalendar
    if getattr(original, "_native_managed_history", False):
        return

    class ManagedCalendar(original):
        _native_managed_history = True

        def __new__(cls, store):
            try:
                resources = current_resources()
            except RuntimeError:
                return original(store)
            if getattr(resources, "_store", None) is not store:
                # Standalone users may supply a store with its own private key.
                return original(store)
            return super().__new__(cls)

        def __init__(self, store):
            super().__init__(store)
            self.ledger = connection(
                engine.DocumentRepository,
                store.dsn,
                store.schema,
                str(current_resources().settings.key),
            )

        def invoke(self, op, **values):
            return json.loads(
                self.ledger.managed_event(
                    json.dumps({"op": op, **values}, ensure_ascii=False)
                )
            )

        def begin(self, identity, source_key):
            self.invoke("begin", identity=identity, key=source_key)

        def register(self, identity, event_id, source_key, line, detail, aliases=()):
            self.invoke(
                "register",
                identity=identity,
                event=event_id,
                key=source_key,
                line=line,
                detail=detail,
                aliases=list(aliases),
            )

        def advance(self, identity, before, after):
            self.invoke("advance", identity=identity, before=before, after=after)

        def due(self, identity, keys=None, limit=20):
            result = []
            for raw, payload, backup in self.ledger.managed_due(
                identity, keys, limit, True
            ):
                row = json.loads(raw)
                for name in ("created_at", "updated_at"):
                    row[name] = datetime.fromisoformat(row[name])
                row.update(payload=payload, backup=backup)
                result.append(row)
            return result

        due._native_full_calendar_history = due

        def due_for_cleanup(self, identity, keys):
            records = []
            for raw, _, _ in self.ledger.managed_due(identity, keys, 20, False):
                row = json.loads(raw)
                records.append({k: row[k] for k in ("source_key", "event_id", "value")})
            return records

        def managed(self, event_id):
            return self.invoke("managed", event=event_id)

        def unresolved_creation(self, identity):
            return self.invoke("unresolved", identity=identity)

        def attention(self, identity):
            return self.invoke("attention", identity=identity)

        def state(self, identity, event_id, state):
            self.invoke("state", identity=identity, event=event_id, state=state)

        def backup(self, identity, event_id, value):
            self.invoke("backup", identity=identity, event=event_id, value=value)

    calendar_managed.ManagedCalendar = ManagedCalendar
