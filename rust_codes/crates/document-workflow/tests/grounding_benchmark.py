"""Measure the warmed, in-process grounding call as used by the WebUI Pipe."""

import json
import os
from pathlib import Path
from statistics import median
import sys
from time import perf_counter_ns

workspace = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(workspace.parent), str(workspace / "crates/eip-workbench/host")]
os.environ.setdefault(
    "RUST_EIP_DOCUMENT_LIBRARY",
    str(workspace / "target/release/libdocument_workflow.so"),
)

from tests.eip_webui import load_application_modules

load_application_modules()
from tests.test_official_document_processor_pipe import SOURCE, _valid_payload
from examples.official_document_workflow.services.values import DocumentValues
from native_document_runtime import NativeValues, shared_engine


def run():
    assert shared_engine() is not None
    document = _valid_payload()["document"]
    engines = {
        "python": DocumentValues.cloud_document_from_payload,
        "rust": NativeValues.cloud_document_from_payload,
    }
    results = []
    for size in (len(SOURCE), 10_000, 80_000):
        source = ("本案例所附施工紀錄已完成複核。\n" * size)[
            : size - len(SOURCE)
        ] + SOURCE
        assert len(source) == size
        expected = engines["python"](document, source, "fixture")
        samples = {key: [] for key in engines}
        for i in range(35):
            for key in ("python", "rust") if i % 2 == 0 else ("rust", "python"):
                start = perf_counter_ns()
                result = engines[key](document, source, "fixture")
                duration = perf_counter_ns() - start
                assert result == expected
                if i >= 5:
                    samples[key].append(duration)
        results.append(
            {
                "source_chars": size,
                "samples_per_engine": len(samples["rust"]),
                "python_median_ms": median(samples["python"]) / 1e6,
                "rust_median_ms": median(samples["rust"]) / 1e6,
                "speedup": median(samples["python"]) / median(samples["rust"]),
            }
        )
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    run()
