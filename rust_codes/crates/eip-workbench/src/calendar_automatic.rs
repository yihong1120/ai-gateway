//! Automatic imports use the same owner-bound source manifest and write lock as browser imports.
use super::*;
use company_netask::calendar_edits;
use document_workflow::CsvFormat;

/// Select a unique live project only for a freshly created, source-verified event.
pub(super) async fn prepare_projects(session: &Session, events: &mut [Value]) -> Result<()> {
    let sources = events
        .iter()
        .map(|e| {
            (e["status"] == "new")
                .then(|| {
                    e["row"]["Description"]
                        .as_str()
                        .and_then(calendar_edits::source_project)
                })
                .flatten()
        })
        .collect::<Vec<_>>();
    let catalogue = if sources.iter().any(Option::is_some) {
        session
            .calendar_projects()
            .await
            .map_err(|_| Error::host())?
    } else {
        Vec::new()
    };
    for (event, source) in events.iter_mut().zip(sources) {
        let Some(name) = source else {
            event["project_match"] = json!({"status":"no_source_project"});
            continue;
        };
        let normalized = calendar_edits::project_name(&name);
        let mut matches = catalogue.iter().filter(|entry| {
            entry["name"]
                .as_str()
                .is_some_and(|n| calendar_edits::project_name(n) == normalized)
        });
        event["project_match"] = match (matches.next(), matches.next()) {
            (Some(project), None) => {
                json!({"status":"matched","document_project":name,"project":project})
            }
            (None, _) => json!({"status":"unmatched","document_project":name}),
            _ => json!({"status":"ambiguous","document_project":name}),
        };
    }
    Ok(())
}

async fn assign<F, Fut>(
    app: &App,
    session: &Session,
    events: &mut [Value],
    authorize: &F,
) -> Result<Value>
where
    F: Fn() -> Fut + Sync,
    Fut: Future<Output = Result<Arc<Session>>> + Send,
{
    let mut assigned = 0;
    let mut private = 0;
    let mut skipped = 0;
    for event in events {
        let Some(id) = event["receipt"]["event_id"].as_str() else {
            skipped += 1;
            continue;
        };
        let decision = &event["project_match"];
        if decision["status"] != "matched" {
            private += 1;
            continue;
        }
        let project = &decision["project"];
        let source = decision["document_project"]
            .as_str()
            .ok_or_else(Error::host)?;
        let line = event["line"].as_str().ok_or_else(Error::host)?;
        let k = native::key(
            session.identity(),
            json!({"calendar_project":{"event_id":id,"project_id":project["id"]}}),
        );
        authorize().await?;
        let keys = vec![k];
        if app
            .calendar
            .journal
            .reserve_event(keys.clone())
            .await
            .map_err(|_| Error::host())?
            != "reserved"
        {
            return Err(Error::invalid("行程專案已有寫入紀錄，請先核對。"));
        }
        let (before, after, receipt) = session
            .assign_calendar_project(id, line, source, project, || async {
                authorize()
                    .await
                    .map(|_| ())
                    .map_err(|_| company_netask::Error::Binding)
            })
            .await
            .map_err(|_| Error::invalid("行程專案或成員已變更，或寫入結果不明，請核對。"))?;
        app.catalog
            .advance_managed(session.identity(), before, after)
            .await
            .map_err(|_| Error::host())?;
        app.calendar
            .journal
            .done(&keys, Some(id))
            .await
            .map_err(|_| Error::host())?;
        event["project_assignment_receipt"] = receipt;
        assigned += 1;
    }
    Ok(json!({"assigned_events":assigned,"private_events":private,"skipped_events":skipped}))
}

pub(crate) async fn import<F, Fut>(
    app: &App,
    owner: &str,
    csv_id: &str,
    bytes: &[u8],
    source_ids: &[String],
    reviewer: &document_workflow::calendar_reconciliation::Reviewer<'_>,
    authorize: F,
) -> Result<Value>
where
    F: Fn() -> Fut + Sync,
    Fut: Future<Output = Result<Arc<Session>>> + Send,
{
    if source_ids.is_empty() || source_ids.len() > 10 || bytes.len() > 4 * 1024 * 1024 {
        return Err(Error::invalid("自動匯入缺少有效的來源或 CSV。"));
    }
    let sources = json!(source_ids);
    let check = || async {
        let session = authorize().await?;
        let (meta, stored, encoding) = native::local_csv(app, owner, csv_id).await?;
        if !matches!(encoding, CsvFormat::NetaskUrlencodedV1)
            || stored != bytes
            || meta["meta"]["eip_group_source_ids"] != sources
            || meta["meta"]["data"]["kind"] != "calendar_csv"
        {
            return Err(Error::stale());
        }
        Ok(session)
    };
    let _gate = app.calendar.write_gate.lock().await;
    let _lock = app
        .calendar
        .journal
        .write_lock()
        .await
        .map_err(|_| Error::host())?;
    let session = check().await?;
    let mut events = native::verified(&app.calendar.journal, &session, bytes, CsvFormat::NetaskUrlencodedV1).await?;
    if events.is_empty() {
        return Err(Error::invalid("行事曆 CSV 沒有可驗證的事項。"));
    }
    native::replay(
        app,
        None,
        owner,
        &session,
        &json!({"id":csv_id,"sources":sources}),
        &mut events,
    )
    .await?;
    let mut result =
        native::write_verified(app, &session, &mut events, &check, Some(reviewer)).await?;
    result["reconciliation"] = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| {
            let mut audit = event["match"]["ai_review"].as_object()?.clone();
            audit.insert("index".into(), json!(index));
            Some(Value::Object(audit))
        })
        .collect::<Vec<_>>()
        .into();
    result["project_assignments"] = assign(app, &session, &mut events, &check).await?;
    result["events"] = json!(events);
    Ok(result)
}
