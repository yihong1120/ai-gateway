"""Exercise the original upload suite with both grouping engines on every result and error."""

from contextlib import ExitStack
from copy import deepcopy
import os
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch

workspace = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(workspace.parent), str(workspace / "crates/eip-workbench/host")]
os.environ.setdefault("RUST_EIP_BIN_DIR", str(workspace / "target/debug"))
from tests.eip_webui import load_application_modules

load_application_modules()
from tests import test_eip_group_processing as team_cases
from tests import test_official_upload_groups as chat_cases
from examples.official_document_workflow.application import (
    group_processing,
    integration,
    multi_agent,
    upload_batch,
)
from native_document_runtime import shared_engine
import native_source_groups as native


def main():
    engine = shared_engine()
    assert hasattr(engine, "verify_upload_groups")
    legacy = upload_batch.validate_groups
    legacy_context = upload_batch.group_context
    counts = {"accepted": 0, "rejected": 0, "contexts": 0, "eip": 0, "analysis": 0}

    def verify(pipe, payload, sources, unread):
        adapter = SimpleNamespace(
            sources=SimpleNamespace(engine=engine),
            reflow_ocr_layout_block_text=pipe.reflow_ocr_layout_block_text,
        )
        try:
            original = legacy(pipe, deepcopy(payload), sources, unread)
        except ValueError as exc:
            try:
                native.verified_groups(adapter, payload, sources, unread)
            except ValueError as native_exc:
                assert str(native_exc) == str(exc), (native_exc, exc)
                counts["rejected"] += 1
                raise
            raise AssertionError(
                "native grouping accepted a rejected model result"
            ) from exc
        result = native.verified_groups(adapter, payload, sources, unread)
        assert original.model_dump() == result.model_dump()
        counts["accepted"] += 1
        for stock, rust in zip(original.groups, result.groups, strict=True):
            members = {sid: object() for sid in sources}
            reference = legacy_context(stock, original.groups, members, sources)
            actual = native.scoped_context(rust, members, sources)
            assert reference == actual, (reference, actual)
            assert list(reference[1]) == list(actual[1])
            counts["contexts"] += 1
        return result

    def context(group, groups, members, sources):
        if hasattr(group, "_native_source_context"):
            return native.scoped_context(group, members, sources)
        return legacy_context(group, groups, members, sources)

    stock_document = group_processing.parse_group_document

    def document(pipe, payload, sources, *, document_source=None):
        # Compare the primary and all grounded-validator inputs, then call the
        # actual validator exactly once so its own errors and call count survive.
        adapter = SimpleNamespace(
            sources=SimpleNamespace(engine=engine),
            reflow_ocr_layout_block_text=pipe.reflow_ocr_layout_block_text,
            valves=pipe.valves,
            cloud_document_from_payload=lambda *args, **kwargs: (args, kwargs),
        )
        options = {"document_source": document_source}
        try:
            reference = stock_document(adapter, payload, sources, **options)
        except ValueError as exc:
            try:
                native.group_document(adapter, payload, sources, **options)
            except ValueError as native_exc:
                assert str(native_exc) == str(exc)
                raise
            raise AssertionError("native analysis accepted a rejected source") from exc
        primary, (args, kwargs) = actual = native.group_document(
            adapter, payload, sources, **options
        )
        assert actual == reference, (actual, reference)
        counts["analysis"] += 1
        return primary, pipe.cloud_document_from_payload(*args, **kwargs)

    async def run_team(pipe, owner, ids, groups, instruction="", emitter=None):
        pipe.sources.engine = engine
        counts["eip"] += 1
        return await native.process_with_team(
            pipe, owner, ids, groups, instruction, emitter
        )

    with ExitStack() as stack:
        for mod in (chat_cases, upload_batch):
            stack.enter_context(patch.object(mod, "validate_groups", verify))
            stack.enter_context(patch.object(mod, "group_context", context))
        for mod in (group_processing, multi_agent):
            stack.enter_context(patch.object(mod, "parse_group_document", document))
        for mod in (team_cases, integration):
            stack.enter_context(patch.object(mod, "process_with_team", run_team))
        suite = unittest.TestSuite(
            unittest.defaultTestLoader.loadTestsFromModule(m)
            for m in (chat_cases, team_cases)
        )
        result = unittest.TextTestRunner().run(suite)
        assert result.wasSuccessful() and not result.skipped
    assert min(counts.values()) > 0, counts
    print("Stock and native upload contracts matched", counts)


if __name__ == "__main__":
    main()
