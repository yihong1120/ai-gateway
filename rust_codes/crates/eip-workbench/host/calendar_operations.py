"""WebUI-owned file lookup, session access and the shared EIP write journal."""

import base64
from functools import partial

from examples.official_document_workflow.application import integration
from examples.official_document_workflow.infrastructure.eip import (
    calendar_csv,
    calendar_sync,
)
from examples.official_document_workflow.infrastructure.eip.calendar_identity import (
    prepare_source_replay,
)
from examples.shared.runtime.io import run_sync


async def execute(resources, current, owner, request):
    revision = request.get("company_revision")
    if revision is not None:

        def allowed():
            account = resources.store.account(owner)
            return bool(account and account["generation"] == revision)

        if not await run_sync(allowed):
            raise ValueError("EIP 綁定已變更；舊帳號的行事曆不能匯入新帳號。")
    op = request["operation"]
    if op == "calendar_input":
        if revision is None:
            rows, transport = await integration.read_csv(owner, request["file_id"])
        else:
            raw = calendar_csv.decode_csv(
                base64.b64decode(request["encoded"], validate=True),
                request["csv_format"],
            )
            if len(raw) > 1048576:
                raise ValueError("CSV 超過 1 MiB。")
            rows, transport = await run_sync(calendar_csv.parse_csv, raw)
        return {"rows": rows, "transport": base64.b64encode(transport).decode("ascii")}
    if op == "calendar_stage":
        return await current.read(
            "stage", base64.b64decode(request["transport"], validate=True)
        )
    journal = await run_sync(lambda: resources.journal)
    review = partial(integration.review_calendar_matches, owner=owner)
    if op == "calendar_commit":
        # Tuples from the source-replay ledger crossed a JSON boundary.
        for event in request["prepared"]:
            if "source_batch" in event:
                pair = event["source_batch"]
                if (
                    not isinstance(pair, list)
                    or len(pair) != 2
                    or not all(isinstance(x, str) for x in pair)
                ):
                    raise ValueError("CSV 來源群組資料無效，未匯入。")
                event["source_batch"] = tuple(pair)
        if revision is not None:
            return await calendar_sync.write_events(
                current.link.adapter, request["prepared"], journal, allowed=allowed
            )
        return await calendar_sync.write_events(
            current.link.adapter, request["prepared"], journal, reviewer=review
        )
    if op != "calendar_check":
        raise ValueError("Invalid calendar operation")
    events = await run_sync(
        calendar_sync.verified_events,
        request["rows"],
        request["staged"],
        current.link.adapter.user_id,
        journal,
    )
    if revision is None:
        await prepare_source_replay(
            events,
            current.link.adapter.user_id,
            journal,
            partial(current.read, "stage"),
            integration.read_csv,
        )
        await calendar_sync.check_existing_events(
            events,
            journal,
            partial(current.read, "calendar_import_matches"),
            reviewer=review,
        )
    states = await run_sync(journal.statuses, [e["key"] for e in events])
    if revision is not None:
        return {
            "prepared": events,
            "events": [
                {"row": e["row"], "status": states.get(e["key"]) or "new"}
                for e in events
            ],
            "account": current.link.account,
            "notice": "僅匯入本人 EIP 私人行事曆、不分享不寄信；工時、回報狀況、完成度不會寫入。預覽 10 分鐘有效。",
        }
    return {
        "prepared": events,
        "account": current.link.account,
        "visibility": "新增行程僅限目前 EIP 帳號本人（不分享、不寄信）；既有行程維持原設定",
        "limitations": "EIP 現有 CSV 匯入介面不讀取 Work Hour、Report Status、Completed；這些值仍保留在下載 CSV，但不會由本次匯入寫入。自訂欄位含逗號或換行時會停止匯入。",
        "events": [
            {
                "row": {k: v for k, v in e["row"].items() if not k.startswith("_")},
                "status": states.get(e["key"])
                or e.get("existing_match", {}).get("status", "new"),
                "reason": e.get("existing_match", {}).get("reason", ""),
            }
            for e in events
        ],
    }
