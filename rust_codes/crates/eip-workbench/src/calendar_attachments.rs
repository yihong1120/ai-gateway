//! Add only this group's renamed source PDFs to newly created events.
use super::*;
use crate::document_jobs::local_outputs;
use company_netask::calendar_edits::Event;
use document_workflow::automatic::AutomaticRecord;

struct Pdf {
    id: String,
    name: String,
    hash: String,
}
pub(crate) struct AttachmentPlan {
    site: String,
    files: Vec<Pdf>,
}

impl AttachmentPlan {
    pub(crate) async fn prepare(
        app: &App,
        owner: &str,
        job: &str,
        outputs: &[Value],
        group: &[String],
        session: &Session,
    ) -> Result<Self> {
        let mut files = Vec::new();
        let mut budget = 0usize;
        let mut seen_sources = std::collections::HashSet::new();
        for file in outputs.iter().filter(|f| f["kind"] == "document_pdf") {
            let id = file["id"].as_str().ok_or_else(Error::host)?;
            let (m, bytes) = local_outputs::read(app, owner, id).await?;
            let name = m["filename"].as_str().ok_or_else(Error::host)?;
            let source = m["meta"]["data"]["source_file_id"]
                .as_str()
                .ok_or_else(Error::host)?;
            if !group.iter().any(|id| id == source)
                || !seen_sources.insert(source.to_owned())
                || !name.to_ascii_lowercase().ends_with(".pdf")
            {
                return Err(Error::invalid("附件必須對應同組的原始文件。"));
            }
            let hash = format!("{:x}", Sha256::digest(&bytes));
            budget += bytes.len();
            let receipt = app
                .catalog
                .receipt(owner, id)
                .await
                .map_err(|_| Error::stale())?;
            if receipt.state != "stored"
                || receipt.job.as_deref() != Some(job)
                || receipt.kind != "document_pdf"
                || receipt.source != source
                || receipt.sha256 != hash
                || receipt.size != bytes.len() as u64
                || receipt.name != name
                || m["meta"]["data"]["output_job_id"] != job
                || m["meta"]["data"]["kind"] != "document_pdf"
                || m["meta"]["eip_group_source_ids"] != json!(group)
                || m["meta"]["file_hash"] != hash
                || !bytes.starts_with(b"%PDF-")
                || bytes.len() > 100_000_000
                || budget > 300 * 1024 * 1024
                || name.len() > 240
                || name.is_empty()
                || name.contains(['/', '\\', '\0'])
            {
                return Err(Error::invalid("附件來源或檔案內容無法確認。"));
            }
            files.push(Pdf {
                id: id.into(),
                name: name.into(),
                hash,
            });
        }
        if files.len() != group.len() || !(1..=10).contains(&files.len()) {
            return Err(Error::invalid("缺少可夾帶的同組原始 PDF。"));
        }
        let site = session
            .attachment_site()
            .await
            .map_err(|_| Error::invalid("無法確認 EIP 附件上傳授權。"))?;
        Ok(Self { site, files })
    }

    pub(crate) async fn deliver<F, Fut>(
        &self,
        app: &App,
        owner: &str,
        record: &AutomaticRecord,
        events: &[Value],
        check: &F,
    ) -> Result<Value>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<Arc<Session>>>,
    {
        let _local = app.calendar.write_gate.lock().await;
        let journal = &app.calendar.journal;
        let _lock = journal.write_lock().await.map_err(|_| Error::host())?;
        let digests = self
            .files
            .iter()
            .map(|f| (&f.name, &f.hash))
            .collect::<Vec<_>>();
        let allowed = || async {
            let s = check().await?;
            if !record
                .attach_renamed_pdf()
                .await
                .map_err(|_| Error::stale())?
            {
                return Err(Error::invalid("行事曆附件授權已變更。"));
            }
            Ok(s)
        };
        let mut attached = 0;
        for event in events {
            let Some(id) = event["receipt"]["event_id"].as_str() else {
                continue;
            };
            let s = allowed().await?;
            let project = &event["project_assignment_receipt"];
            let sharing = project["sharing"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|v| v.as_str().map(str::to_owned).ok_or_else(Error::host))
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()?;
            let edit = Event {
                line: event["line"].as_str().ok_or_else(Error::host)?,
                owner: s.identity(),
                id,
                project: project["project_id"].as_str().unwrap_or(""),
                sharing: sharing.as_deref(),
            };
            let before = s.visible_detail_rows(id).await.map_err(|_| Error::host())?;
            edit.edit(&before, true).map_err(Error::invalid)?;
            let key = native::key(
                s.identity(),
                json!({"calendar_attachment":{"event_id":id,"files":digests}}),
            );
            match journal
                .reserve_event(vec![key.clone()])
                .await
                .map_err(|_| Error::host())?
                .as_str()
            {
                "done" => continue,
                "reserved" => (),
                _ => return Err(Error::invalid("先前附件寫入結果不明，請核對行程。")),
            }
            let mut uploaded = Vec::new();
            for f in &self.files {
                let (_, data) = local_outputs::read(app, owner, &f.id).await?;
                if format!("{:x}", Sha256::digest(&data)) != f.hash {
                    return Err(Error::stale());
                }
                uploaded.push(
                    allowed()
                        .await?
                        .upload_calendar_pdf(&f.name, &data)
                        .await
                        .map_err(|_| Error::host())?,
                );
            }
            let verified = allowed().await?;
            if let Some(expected) = &sharing {
                let catalogue = verified
                    .calendar_projects()
                    .await
                    .map_err(|_| Error::host())?;
                let original = &event["project_match"]["project"];
                if original["id"] != edit.project
                    || !catalogue.contains(original)
                    || expected.is_empty()
                {
                    return Err(Error::invalid(
                        "專案成員或分享範圍已變更，已保留附件待核對。",
                    ));
                }
            }
            allowed()
                .await?
                .attach_uploaded(&edit, &before, &self.site, &uploaded)
                .await
                .map_err(|_| Error::invalid("行事曆附件更新結果待核對。"))?;
            let after = s.visible_detail_rows(id).await.map_err(|_| Error::host())?;
            edit.attached(&after, &uploaded).map_err(Error::invalid)?;
            for (f, item) in self.files.iter().zip(&uploaded) {
                let link = item["url"].as_str().ok_or_else(Error::host)?;
                let bytes = allowed()
                    .await?
                    .read_calendar_pdf(
                        id,
                        &f.name,
                        link,
                        item["size"].as_u64().ok_or_else(Error::host)? as usize,
                    )
                    .await
                    .map_err(|_| Error::host())?;
                if format!("{:x}", Sha256::digest(bytes)) != f.hash {
                    return Err(Error::invalid("EIP 附件讀回內容不符。"));
                }
            }
            app.catalog
                .advance_managed(s.identity(), before, after)
                .await
                .map_err(|_| Error::host())?;
            journal
                .done(&[key], Some(id))
                .await
                .map_err(|_| Error::host())?;
            attached += 1;
        }
        Ok(json!({"attached_events":attached,"skipped_events":events.len()-attached}))
    }
}
