"""Compare Rust metadata grounding, filename selection and rejection to deployed Python."""

from copy import deepcopy
from dataclasses import asdict
import importlib.util
import json
from pathlib import Path
import random
import subprocess
import sys

workspace = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(workspace.parent))
from tests.test_official_document_processor_pipe import SOURCE, _valid_payload
from examples.official_document_workflow.services.values import DocumentValues
from examples.official_document_workflow.domain.documents import CloudExtractionError

engine = workspace / "target/debug/verify-grounded-document"
library = None
if "--library" in sys.argv[1:]:
    spec = importlib.util.spec_from_file_location(
        "_gateway_document", workspace / "target/debug/libdocument_workflow.so"
    )
    library = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(library)
base = _valid_payload()["document"]
cases = [(base, SOURCE, True), (base, SOURCE, False)]
for name in (
    "issued_date",
    "reference_number",
    "subject",
    "recipient",
    "handling_unit",
    "filename_subject",
    "calendar_subject",
):
    for changed in (None, "未指定", {}, "不存在", "A\0B", "中\n文", "A" * 1202):
        for key in ("value", "evidence"):
            doc = deepcopy(base)
            (doc if key == "value" else doc["evidence"])[name] = changed
            cases.append((doc, SOURCE, False))
for mode in ("generated", "verbatim", "unknown"):
    for parts in (
        [],
        [""],
        ["施工"],
        ["限\r\n期", "不得展延"],
        ["不得展延", "限期"],
        ["限期", "限期"],
    ):
        doc = deepcopy(base)
        doc["calendar_description"] = {
            "mode": mode,
            "value": "限期\n不得展延",
            "evidence": parts,
        }
        cases.append((doc, SOURCE + "限期不得展延", True))
for date in (
    "2024-02-29",
    "2025-02-29",
    "2026-8-13",
    "0000-10-01",
    "1910-08-13",
    "3912-08-13",
    "3822-02-28",
):
    doc = deepcopy(base)
    doc["issued_date"] = date
    cases.append((doc, SOURCE, True))
rng = random.Random(2026)
words = [
    "S-02",
    "S-02A",
    "工程",
    "cm²",
    "黏結",
    "A",
    "AB",
    "3000 psi",
    "98/4",
    "另案",
    "3000psi",
    "cm",
    "10",
    "請查照",
    "材料試驗",
]
for _ in range(85):
    doc = deepcopy(base)
    subject = "來函檢附施工單位送審之結構材料試驗報告與履約資訊：" + " ".join(
        rng.choices(words, k=9)
    )
    doc["subject"] = doc["evidence"]["subject"] = subject
    doc["filename_keywords"] = rng.choices(words, k=4)
    doc["filename_subject"] = "、".join(rng.choices(doc["filename_keywords"], k=2))
    cases.append((doc, SOURCE + "\n" + subject, False))
for doc, source, description in cases:
    args = {
        "document": doc,
        "source": source,
        "model": "fixture",
        "validate_calendar_description": description,
    }
    try:
        expected = asdict(
            DocumentValues.cloud_document_from_payload(
                doc,
                source,
                "fixture",
                validate_calendar_description=description,
            )
        )
        expected["filename_keywords"] = list(expected["filename_keywords"])
    except (ValueError, CloudExtractionError) as error:
        expected = {"validation_error": str(error)}
    raw = json.dumps(args, ensure_ascii=False)
    replies = [subprocess.check_output([engine], input=raw.encode())]
    if library is not None:
        replies.append(library.verify_document(raw))
    for result in replies:
        got = json.loads(result)
        got = got.get("document", got)
        assert got == expected, {
            k: (got.get(k), expected.get(k))
            for k in got.keys() | expected.keys()
            if got.get(k) != expected.get(k)
        }
print(
    f"{len(cases)} deployed Python/Rust grounded document cases passed for {len(replies)} entry points"
)
