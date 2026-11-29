"""Keep the authenticated Netask I/O while selecting and verifying its edits in Rust."""

import json


def install(engine):
    from examples.official_document_workflow.infrastructure.eip import (
        calendar_attachments,
        calendar_identity,
        calendar_projects,
        calendar_repair,
    )

    def project_name(description):
        return None if description is None else engine.source_project(description)

    def normalize(name):
        return engine.normalize_project(name or "")

    def invoke(
        op, detail, line, user, event, project, sharing, *, extra=None, fresh=True
    ):
        return json.loads(
            engine.edit_event(
                op,
                json.dumps(detail, ensure_ascii=False),
                line,
                user,
                event,
                project,
                sharing,
                json.dumps(extra, ensure_ascii=False),
                fresh,
            )
        )

    def repair(
        detail,
        line,
        user_id,
        event_id,
        expected_fingerprint,
        *,
        project_id="",
        sharing=None,
    ):
        return invoke(
            "repair",
            detail,
            line,
            user_id,
            event_id,
            project_id,
            sharing,
            fresh=calendar_repair.fingerprint(detail) == expected_fingerprint,
        )

    def assign(detail, line, user_id, event_id, project_id, *, sharing=None):
        return invoke("assign", detail, line, user_id, event_id, project_id, sharing)

    def assigned(before, after, line, user_id, event_id, project_id, *, sharing=None):
        return invoke(
            "assigned",
            before,
            line,
            user_id,
            event_id,
            project_id,
            sharing,
            extra=after,
        )

    def attach(
        detail,
        line,
        user_id,
        event_id,
        site_id,
        attachments,
        *,
        project_id="",
        sharing=None,
    ):
        return invoke(
            "attach",
            detail,
            line,
            user_id,
            event_id,
            project_id,
            sharing,
            extra={"site": site_id, "files": attachments},
        )

    async def attach_event(
        adapter, event_id, line, files, *, project_id="", sharing=None
    ):
        user = adapter.user_id
        fields = engine.validate_wire(line, user)
        if not event_id:
            raise ValueError("缺少已驗證的 EIP 行程識別碼，未上傳附件。")
        before = await adapter.calendar_detail(event_id)
        engine.verify_detail(
            json.dumps(before, ensure_ascii=False),
            fields,
            user,
            event_id,
            project_id,
            sharing,
        )
        if not 1 <= len(files) <= 10:
            raise ValueError("行事曆附件數量不符合限制，未上傳。")
        invoke("repair", before, line, user, event_id, project_id, sharing)
        uploaded = [
            await adapter.upload_calendar_attachment(name, payload)
            for name, payload in files
        ]
        params = attach(
            before,
            line,
            user,
            event_id,
            await adapter.calendar_site_id(),
            uploaded,
            project_id=project_id,
            sharing=sharing,
        )
        await adapter.rpc("Update", **params)
        after = await adapter.calendar_detail(event_id)
        receipt = invoke(
            "attached", after, line, user, event_id, project_id, sharing, extra=uploaded
        )
        track = getattr(adapter, "calendar_managed_update", None)
        if track is not None:
            await track(before, after)
        return receipt

    calendar_attachments.attach_event = attach_event
    calendar_projects.project_name_from_description = (
        calendar_identity.project_name_from_description
    ) = project_name
    calendar_projects.normalize_project_name = (
        calendar_identity.normalize_project_name
    ) = normalize
    calendar_projects.repair_parameters = calendar_repair.repair_parameters = repair
    calendar_projects.project_assignment_parameters = assign
    calendar_projects.verify_project_assignment_detail = assigned
    calendar_attachments.attachment_parameters = attach
