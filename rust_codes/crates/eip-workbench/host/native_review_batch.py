"""Adapt authenticated EIP snapshots and the installed model reviewer to the Rust batch plan."""

from copy import deepcopy
import json


def install(engine, review, sync):
    async def resolve_matches(events, matches, reviewer):
        rows = []
        records = {}
        for slot, (event, match) in enumerate(zip(events, matches, strict=True)):
            context = match.get("review_context")
            if match.get("status") == "conflict" and context:
                records[slot] = event, match, context
                cache = event.get("_ai_match_cache")
                fingerprint = (
                    cache.get("fingerprint")
                    if isinstance(cache, dict) and isinstance(cache.get("result"), dict)
                    else None
                )
                # This encoding is part of the persisted Python cache key. Keep
                # all keys and the original numeric and Unicode representation.
                raw = json.dumps(context, sort_keys=True, ensure_ascii=False)
                rows.append(
                    (slot, raw, fingerprint if isinstance(fingerprint, str) else None)
                )
        plan = json.loads(
            engine.plan_calendar_reviews(
                rows, reviewer is not None, review.REVISION_DAYS
            )
        )
        pending = plan["pending"]
        updates = dict(plan["manual"])
        for slot in plan["cached"]:
            updates[slot] = dict(records[slot][0]["_ai_match_cache"]["result"])
        checks = []
        for chunk in plan["chunks"]:
            request = []
            for index in chunk:
                _, _, context = records[pending[index][0]]
                request.append(
                    {
                        "index": index,
                        "incoming": context["incoming"],
                        "candidates": [
                            {"candidate_index": n, "event": c["event"]}
                            for n, c in enumerate(context["candidates"])
                        ],
                    }
                )
            response = review.Review.model_validate(
                await reviewer({"events": deepcopy(request)})
            )
            order = engine.calendar_review_order(
                chunk, [str(check.index) for check in response.checks]
            )
            checks.extend(response.checks[n] for n in order)

        # Stage every decision first. A late shape, index, evidence or model
        # failure must leave the caller's events, match records and cache intact.
        results = [
            review.apply_check(records[slot][2], check)
            for (slot, _), check in zip(pending, checks, strict=True)
        ]
        for (slot, digest), result in zip(pending, results, strict=True):
            event, _, _ = records[slot]
            event["_ai_match_cache"] = {"fingerprint": digest, "result": result}
            updates[slot] = result
        for slot, result in sorted(updates.items()):
            _, match, _ = records[slot]
            match.clear()
            match.update(result)

    review.resolve_matches = sync.resolve_matches = resolve_matches
