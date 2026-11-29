"""Exercise batch decisions through the same installed callback used by calendar import."""

from copy import deepcopy
from functools import lru_cache
import importlib.util
import json
import sys
import unittest
from unittest.mock import AsyncMock

from examples.official_document_workflow.domain.calendar import match_review
from examples.official_document_workflow.infrastructure.eip import calendar_sync
from tests.test_calendar_deduplication_mechanism import manual_pair
from tests.test_eip_shared_revisions import answer, context


@lru_cache(maxsize=1)
def stock():
    spec = importlib.util.spec_from_file_location(
        "_stock_calendar_review", match_review.__file__
    )
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def manual():
    incoming, event = manual_pair()
    return {
        "incoming": incoming,
        "candidates": [
            {
                "event_id": name,
                "event": deepcopy(event),
                "comparison": "conflict",
                "shared": shared,
            }
            for name, shared in [("a1", False), ("z2", True), ("a2", True)]
        ],
    }


def conflict(ctx):
    return {"status": "conflict", "review_context": deepcopy(ctx)}


def response(payload):
    checks = []
    for item in reversed(payload["events"]):
        check = answer()["checks"][0]
        check["index"] = item["index"]
        evidence = check["candidates"][0]
        check["candidates"] = [
            dict(evidence, candidate_index=c["candidate_index"])
            for c in item["candidates"]
        ]
        checks.append(check)
    return {"checks": checks}


class NativeReviewBatch(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.original = stock()
        self.assertEqual(match_review.resolve_matches.__module__, "native_review_batch")
        self.assertIs(match_review.resolve_matches, calendar_sync.resolve_matches)

    async def compare(self, contexts, cache=None):
        actual = []
        for resolver in (self.original.resolve_matches, calendar_sync.resolve_matches):
            matches = [conflict(c) for c in contexts]
            events = deepcopy(cache) if cache is not None else [{} for _ in matches]
            reviewer = AsyncMock(side_effect=response)
            try:
                await resolver(events, matches, reviewer)
                error = None
            except ValueError as e:
                error = str(e)
            actual.append(
                (events, matches, [a.args[0] for a in reviewer.await_args_list], error)
            )
        self.assertEqual(actual[0], actual[1])
        return actual[1]

    async def test_manual_choice_shared_then_id_and_clock_conflict(self):
        ctx = manual()
        _, matches, calls, error = await self.compare([ctx])
        self.assertEqual((calls, error), ([], None))
        self.assertEqual(matches[0]["receipt"]["event_id"], "a2")
        ctx["candidates"][1]["event"]["start_time"] = "943"
        _, matches, calls, error = await self.compare([ctx])
        self.assertEqual((matches[0]["status"], calls, error), ("conflict", [], None))

    async def test_complete_fingerprint_prompt_and_raw_cache_across_versions(self):
        ctx = context()
        ctx["candidates"][0]["event"]["vendor_extension"] = {
            "z": '引號"\n\t🎵',
            "é": [1e-5, -0.0, True, None],
        }
        ev, _, calls, error = await self.compare([ctx])
        self.assertIsNone(error)
        self.assertEqual(
            ev[0]["_ai_match_cache"]["fingerprint"], self.original.fingerprint(ctx)
        )
        self.assertEqual(
            calls[0]["events"][0]["candidates"][0]["event"],
            ctx["candidates"][0]["event"],
        )
        ev[0]["_ai_match_cache"]["result"]["original_extension"] = {"opaque": ["X", 2]}
        _, matches, calls, _ = await self.compare([ctx], ev)
        self.assertFalse(calls)
        self.assertEqual(matches[0]["original_extension"], {"opaque": ["X", 2]})
        ctx["candidates"][0]["event"]["vendor_extension"]["z"] += " "
        _, _, calls, _ = await self.compare([ctx], ev)
        self.assertEqual(len(calls), 1)

    async def test_streamed_input_retains_original_records_and_detects_different_lengths(
        self,
    ):
        events, matches = [{}], [conflict(context())]
        await calendar_sync.resolve_matches(
            iter(events), iter(matches), AsyncMock(side_effect=response)
        )
        self.assertEqual(matches[0]["status"], "existing")
        self.assertIn("_ai_match_cache", events[0])
        with self.assertRaises(ValueError):
            await calendar_sync.resolve_matches(
                iter([{}, {}]), iter([conflict(context())]), None
            )

    async def test_character_budget_is_inclusive_and_preserves_full_text(self):
        ctx = context()
        ctx["incoming"]["opaque"] = '\n🎵"'
        packet = {
            "events": [
                {
                    "index": 0,
                    "incoming": ctx["incoming"],
                    "candidates": [
                        {"candidate_index": 0, "event": ctx["candidates"][0]["event"]}
                    ],
                }
            ]
        }
        ctx["incoming"]["opaque"] += "圖" * (
            120000 - len(json.dumps(packet, ensure_ascii=False))
        )
        self.assertEqual(len(json.dumps(packet, ensure_ascii=False)), 120000)
        _, _, calls, error = await self.compare([ctx])
        self.assertEqual((len(calls), error), (1, None))
        ctx["incoming"]["opaque"] += "圖"
        _, _, calls, error = await self.compare([ctx])
        self.assertEqual(
            (calls, error), ([], "AI 行程核對原文超出範圍，未新增；未截斷內容猜測。")
        )

    async def test_whole_batch_caps_and_indices_in_every_chunk(self):
        ctx = context()
        plain = deepcopy(ctx)
        plain["candidates"][0]["event"]["custom_fields"] = list(
            plain["incoming"]["custom_fields"]
        )
        _, _, calls, error = await self.compare([plain] * 4 + [ctx] * 3 + [plain])
        self.assertIsNone(error)
        self.assertEqual(
            [[e["index"] for e in c["events"]] for c in calls],
            [[0, 1, 2, 3], [4, 5], [6, 7]],
        )
        _, _, calls, error = await self.compare([ctx] * 33)
        self.assertEqual(
            (calls, error), ([], "AI 行程核對批次過多，未新增；請分批處理。")
        )
        ctx["candidates"] *= 32
        _, _, calls, error = await self.compare([ctx] * 5)
        self.assertEqual(
            (calls, error), ([], "AI 行程核對候選過多，未新增；請分批處理。")
        )

    async def test_late_invalid_response_cannot_apply_any_manual_cached_or_model_result(
        self,
    ):
        ctx = context()
        for invalid in ("index", "evidence", "timeout"):
            matches = [conflict(c) for c in [manual(), ctx, ctx, ctx, ctx]]
            events = [{} for _ in matches]
            events[1]["_ai_match_cache"] = {
                "fingerprint": self.original.fingerprint(ctx),
                "result": {"status": "existing", "opaque": [1]},
            }
            before = deepcopy((events, matches))

            async def reviewer(payload):
                r = response(payload)
                if payload["events"][-1]["index"] == 2:
                    if invalid == "index":
                        r["checks"][0]["index"] = 10**40
                    elif invalid == "evidence":
                        r["checks"][0]["candidates"][0]["incoming_quote"] = (
                            "這並非真實的日曆引文"
                        )
                    else:
                        raise TimeoutError("review unavailable")
                return r

            with self.assertRaises((ValueError, TimeoutError)):
                await calendar_sync.resolve_matches(events, matches, reviewer)
            self.assertEqual((events, matches), before)
