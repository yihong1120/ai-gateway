"""Bind the Rust private-import wire and detail checks to the installed WebUI runtime."""

import importlib.util
import json
import os
import shutil
from pathlib import Path


def install():
    from examples.official_document_workflow.infrastructure.eip import (
        calendar_csv,
        calendar_sync,
        calendar_verification,
        netask,
    )

    directory = os.environ.get("RUST_EIP_BIN_DIR")
    library = os.environ.get("RUST_EIP_NETASK_LIBRARY")
    if not library:
        if directory is None:
            executable = shutil.which("prepare-calendar-csv")
            if executable is None:
                raise RuntimeError(
                    "Set RUST_EIP_BIN_DIR or RUST_EIP_NETASK_LIBRARY for the native EIP runtime"
                )
            directory = Path(executable).parent
        library = Path(directory) / "libcompany_netask.so"
    spec = importlib.util.spec_from_file_location("_gateway_netask", library)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)

    from native_journal import install as install_journal

    documents = install_journal(
        os.getenv("RUST_EIP_DOCUMENT_LIBRARY")
        or Path(library).with_name("libdocument_workflow.so")
    )
    from native_receipts import install as install_receipts
    from native_dates import install as install_dates
    from native_reminders import install as install_reminders

    from native_managed_calendar import install as install_managed

    install_managed(documents)
    install_receipts(documents)
    install_dates(documents)
    install_reminders(documents)

    def minutes(value, *, allow_end_of_day=False):
        return module.csv_minutes(value, allow_end_of_day)

    def line(row, user_id):
        return module.import_line(["" if x is None else str(x) for x in row], user_id)

    def detail(rows, fields, user_id, event_id, *, project_id="", sharing=None):
        verified = module.verify_detail(
            json.dumps(rows, ensure_ascii=False),
            fields,
            user_id,
            event_id,
            project_id,
            sharing,
        )
        return {"event_id": event_id, "detail_verified": verified}

    def parse_csv(payload, *, default_duration_minutes=None, csv_format="plain"):
        if default_duration_minutes is not None and (
            type(default_duration_minutes) is not int
            or default_duration_minutes not in (60, 120)
        ):
            raise ValueError("預留時間僅允許 60 或 120 分鐘。")
        rows, transport = documents.calendar_import(
            payload, csv_format, default_duration_minutes
        )
        return json.loads(rows), transport

    async def verify_import(client, line):
        fields = module.validate_wire(line, client.user_id)
        listing = await client.rpc(
            "List",
            ap_name="cm",
            start_date=fields[1],
            end_date=fields[1],
            __tag="event_list",
            strict_json=True,
        )
        event = module.committed_id(
            json.dumps(listing, ensure_ascii=False), fields, client.user_id
        )
        return detail(
            await client.calendar_detail(event), fields, client.user_id, event
        )

    async def commit(client, line):
        wire = module.import_payload(line, client.user_id)
        await client.rpc(
            "Update",
            ap_name="cm",
            subitem="import",
            __tag="import_ready",
            language="tw",
            import_data=wire,
        )
        return await verify_import(client, line)

    netask.Netask.commit = commit
    calendar_verification.verify_import = verify_import
    calendar_csv.csv_minutes = calendar_sync.csv_minutes = netask.csv_minutes = minutes
    calendar_sync.import_line = netask.import_line = line
    calendar_verification.validate_wire = module.validate_wire
    calendar_verification.verify_detail = detail
    calendar_csv.parse_csv = parse_csv
    from native_preview import install as install_preview

    install_preview(module)
    from native_calendar_write import install as install_write

    install_write(documents)
    from native_calendar_edits import install as install_edits

    install_edits(module)
    from native_calendar_delivery import install as install_delivery

    install_delivery(module)
    from native_calendar_evidence import install as install_evidence

    install_evidence(documents)
    return module
