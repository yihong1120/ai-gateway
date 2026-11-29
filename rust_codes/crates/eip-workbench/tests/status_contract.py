"""Compare native EIP status to the deployed Python route with real encrypted rows."""

import importlib
import sys
from types import ModuleType, SimpleNamespace
from unittest.mock import patch

from fastapi import Response


async def verify(get, db, resources, generation):
    auth = ModuleType("open_webui.utils.auth")
    auth.get_verified_user = lambda: None
    auth.get_current_user = lambda: None
    with patch.dict(sys.modules, {"open_webui.utils.auth": auth}):
        routes = importlib.import_module(
            "examples.official_document_workflow.api.routes"
        )
    for owner in ("alice", "bob"):
        db.discover(
            owner,
            owner,
            [
                {
                    "id": str(i),
                    "subject": owner + "-" + str(i),
                    "folder": "inbox",
                    "date": (
                        "2026-08-04T16:23:04+00:00" if i % 2 else "2026-08-04 00:01:02"
                    ),
                }
                for i in range(7)
            ],
        )
    saved = db.tasks("alice")[0]
    p = saved["payload"]
    p.update(
        input_issue={"reason": "review"},
        output={
            "errors": ["fixture error"],
            "calendar_pending": ["pending"],
            "validation_issues": [{"reason": "calendar"}],
            "files": [{"id": "owned"}],
        },
    )
    db.save_task(saved, "needs_review", p)
    assert db.account("alice")["generation"] == generation
    for who, page, size in [("alice", 1, 5), ("alice", 99, 3), ("bob", 1, 2)]:
        with patch.object(routes, "current_resources", return_value=resources):
            expected = await routes.status(
                Response(), SimpleNamespace(id=who), page, size
            )
        actual = await get(
            f"status?automatic_page={page}&automatic_page_size={size}", who
        )
        assert actual.status_code == 200, actual.text
        result = actual.json()
        # The native worker also exposes its persisted jobs, which the legacy
        # in-memory authority did not know about.
        result["jobs"] = [
            j for j in result["jobs"] if not j["id"].startswith("native-")
        ]
        for name in result:
            if name == "automatic_results":
                assert len(result[name]) == len(expected[name])
                for l, r in zip(result[name], expected[name]):
                    assert l == r, {
                        k: (l.get(k), r.get(k)) for k in l if l.get(k) != r.get(k)
                    }
            else:
                assert result[name] == expected[name], (
                    name,
                    result[name],
                    expected[name],
                )
    assert (await get("status?automatic_page_size=21", "alice")).status_code == 422
    missing = await get("jobs/legacy-alice", "bob")
    assert missing.status_code == 404 and "alice" not in missing.text
    print(
        "Workbench status exactly matched the deployed Python route for two owners, UTC/local timestamps, encrypted output history, pagination and legacy jobs."
    )
