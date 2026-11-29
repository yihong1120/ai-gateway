"""Bind the Rust calendar ledger to the WebUI Journal ABI and existing task-scoped locks."""

import importlib.util
from pathlib import Path


def install(library):
    from examples.official_document_workflow.infrastructure.storage import state

    spec = importlib.util.spec_from_file_location("_gateway_document", Path(library))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)

    if getattr(state.Journal, "_native_calendar_journal", False):
        return module

    class Journal(state.Journal):
        _native_calendar_journal = True

        def __init__(self, **kwargs):
            super().__init__(**kwargs)
            self._store = module.CalendarJournal(self.dsn, self.schema)

        def statuses(self, keys):
            return self._store.statuses(list(keys))

        def reserve(self, key):
            return self._store.reserve(key)

        def source_manifest(self, key):
            return self._store.source_manifest(key)

        def reserve_source_batch(self, key, manifest):
            self._store.reserve_source_batch(key, manifest)

        def reserve_event(self, key, aliases=()):
            return self._store.reserve_event([key, *aliases])

        def done(self, key, *, aliases=(), receipt=None):
            event = (
                receipt.get("event_id")
                if receipt and receipt.get("detail_verified") is True
                else None
            )
            self._store.done([key, *aliases], event or None)

    state.Journal = Journal
    return module
