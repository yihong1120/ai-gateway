"""Owned calendar preview, binding verification and durable confirmed-write contract."""

import csv
import hashlib
import io
from unittest.mock import AsyncMock, patch

import psycopg
from examples.official_document_workflow.infrastructure.eip import calendar_csv
from examples.official_document_workflow.infrastructure.storage import state


def company_schema(dsn):
    with psycopg.connect(dsn) as conn:
        conn.execute("CREATE SCHEMA company_agent_calendar")
        conn.execute("SET LOCAL search_path TO company_agent_calendar")
        conn.execute(
            "CREATE TABLE eip_calendar_sources(owner text,job text,artifact text,revision text,csv_format text)"
        )
        conn.execute(
            "CREATE TABLE artifacts(id text,owner text,job text,sha text,data bytea)"
        )
        conn.execute(
            "CREATE TABLE audit(job text,owner text,action text,status text,at double precision)"
        )


async def scenario(client, resources, dsn):
    import calendar_operations as host
    from native_calendar import install

    install()
    adapter = resources.state.links["alice"].adapter
    adapter.user_id = "1709"
    resources.journal = state.Journal(dsn=dsn, schema="eip_contract")
    config = {"generation": "saved-1"}
    resources.store.account = lambda who: config.copy() if who == "alice" else None
    output = io.StringIO(newline="")
    writer = csv.DictWriter(output, fieldnames=calendar_csv.CALENDAR_HEADERS)
    writer.writeheader()
    writer.writerow(
        {
            "Subject": "工程+檢查",
            "Start Date": "2026/11/28",
            "End Date": "2026/11/28",
            "Description": "企業",
            "All day event": "真",
        }
    )
    payload = output.getvalue().encode("utf-8-sig")
    rows, transport = calendar_csv.parse_csv(payload)
    remote = [""] * 29
    remote[0] = "工程+檢查"
    remote[1] = remote[3] = "2026/11/28"
    remote[5] = "真"
    remote[19] = "企業"
    adapter.stage = AsyncMock(return_value=[remote])
    adapter.calendar_import_matches = AsyncMock(
        side_effect=lambda lines: [{"status": "new"} for _ in lines]
    )
    adapter.commit = AsyncMock(
        return_value={"event_id": "test-event", "detail_verified": True}
    )
    with psycopg.connect(dsn) as conn:
        conn.execute(
            "INSERT INTO company_agent_calendar.artifacts VALUES(%s,%s,%s,%s,%s)",
            ("a", "alice", "job", hashlib.sha256(payload).hexdigest(), payload),
        )
        conn.execute(
            "INSERT INTO company_agent_calendar.eip_calendar_sources VALUES('alice','job','a','saved-1','plain')"
        )

    async def call(route, body, owner="alice", action=True):
        header = "X-Company-Action" if route.startswith("/agents/") else "X-EIP-Action"
        return await client.post(
            route,
            headers={
                "Origin": "https://example.test",
                "Authorization": "Bearer " + owner,
                header: "1" if action else "0",
            },
            json=body,
        )

    # File-origin previews annotate durable source identities. The token crosses
    # the socket as JSON and must reconstitute its source-batch receipt at commit.
    rows[0]["_eip_origin"] = {
        "scope": "scope-1",
        "owner": "alice",
        "prior_csv_ids": [],
        "duration": None,
    }
    with patch.object(
        host.integration, "read_csv", AsyncMock(return_value=(rows, transport))
    ):
        generic = "/api/v1/eip"
        company = "/agents/calendar"
        assert (
            await call(generic + "/preview", {"file_id": "f"}, action=False)
        ).status_code == 403
        preview = await call(generic + "/preview", {"file_id": "f"})
        assert preview.status_code == 200, preview.text
        info = preview.json()
        assert (
            info["events"][0]["status"] == "new"
            and "prepared" not in info
            and info["account"] == "account-alice"
        )
        approve = {"token": info["token"], "confirm": True}
        assert (await call(generic + "/confirm", approve, "bob")).status_code == 400
        assert (await call(company + "/confirm", approve)).status_code == 400
        assert (
            await call(generic + "/confirm", dict(approve, confirm=False))
        ).status_code == 422
        assert (
            await call(company + "/preview", {"artifact_id": "a"}, "bob")
        ).status_code in (400, 422)
        other = await call(company + "/preview", {"artifact_id": "a"})
        assert other.status_code == 200, other.text
        assert "notice" in other.json()
        confirmed = await call(
            company + "/confirm", dict(approve, token=other.json()["token"])
        )
        assert confirmed.status_code == 200 and confirmed.json() == {
            "created": 1,
            "skipped": 0,
        }, confirmed.text
        again = await call(generic + "/confirm", approve)
        assert again.status_code == 200 and again.json() == {
            "created": 0,
            "skipped": 1,
        }, again.text
        assert adapter.commit.await_count == 1
        with psycopg.connect(dsn) as db:
            assert (
                db.execute(
                    "SELECT count(*) FROM company_agent_calendar.audit"
                ).fetchone()[0]
                == 1
            )
            db.execute("UPDATE company_agent_calendar.artifacts SET sha='changed'")
        assert (
            await call(company + "/confirm", dict(approve, token=other.json()["token"]))
        ).status_code != 200
        assert adapter.commit.await_count == 1
    # Existing manual document fixture uses a transient session.
    resources.store.account = lambda who: None
    print(
        "Calendar HTTP passed two types of preview, owner/scope isolation, tampered CSV and duplicate-confirm suppression.",
        flush=True,
    )
