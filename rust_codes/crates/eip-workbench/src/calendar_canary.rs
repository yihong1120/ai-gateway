//! Run a single operator-authorised synthetic event through the normal staged private write.
use super::*;
use company_netask::{calendar_wire, decode_calendar_detail};
use document_workflow::{CalendarRow, CsvFormat, calendar_journal::Journal};
use std::env;

#[derive(Debug)]
struct Stage(String);
impl std::fmt::Display for Stage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Stage {}
fn stage(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    Box::new(Stage(message.into()))
}

async fn verify(session: &Session, line: &str, id: &str) -> document_workflow::Result<String> {
    let detail = session.visible_detail_rows(id).await?;
    let fields = calendar_wire::validate(line, session.identity())?
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    calendar_wire::verify_detail(&detail, &fields, session.identity(), id, "", None)?;
    let attachments =
        decode_calendar_detail(detail.as_array().ok_or("invalid canary detail")?, id)?;
    let persisted = detail[0].as_array().ok_or("invalid canary form")?;
    let empty = |value: &Value| value.is_null() || value == "" || value == "0" || value == 0;
    if !attachments["attachments"]
        .as_array()
        .is_some_and(Vec::is_empty)
        || detail.as_array().map(Vec::len) != Some(2)
        || ![6, 7, 17, 22, 23, 33]
            .iter()
            .all(|idx| empty(&persisted[*idx]))
        || persisted[37..42]
            .iter()
            .zip(&fields[23..28])
            .any(|(got, want)| got != want)
    {
        return Err(stage("private canary readback failed"));
    }
    session.verify().await?;
    detail_hash(detail)
}

fn detail_hash(mut detail: Value) -> document_workflow::Result<String> {
    let token = detail
        .get_mut(0)
        .and_then(|r| r.get_mut(1))
        .ok_or("invalid canary form")?;
    *token = Value::Null;
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&detail)?)
    ))
}

fn source_hash(path: Option<&std::path::Path>) -> document_workflow::Result<Option<String>> {
    path.map(|p| {
        let raw = crate::document_jobs::canary::read_source(p).map_err(|e| stage(e.1))?;
        Ok(format!("{:x}", Sha256::digest(raw)))
    })
    .transpose()
}

async fn replay(
    journal: &Journal,
    session: &Session,
    slot: &String,
    binding: &Value,
    tag: &str,
    day: NaiveDate,
) -> document_workflow::Result<Option<Value>> {
    let keys = std::slice::from_ref(slot);
    let states = journal
        .statuses(keys)
        .await
        .map_err(|_| stage("could not read private calendar receipts"))?;
    let Some(state) = states.get(slot) else {
        return Ok(None);
    };
    if state != "done" {
        return Err(stage("canary receipt requires review"));
    }
    let proof: Value = serde_json::from_str(
        &journal
            .source_manifest(slot)
            .await?
            .ok_or("canary proof unavailable")?,
    )?;
    let ids = journal.recorded_events(keys).await?;
    let [id] = ids.as_slice() else {
        return Err(stage("canary receipt mismatch"));
    };
    if proof["binding"] != *binding || proof["id"] != id.as_str() {
        return Err(stage("canary receipt mismatch"));
    }
    session.verify().await?;
    let list = session
        .visible_calendar_rows(&day.to_string(), &day.to_string())
        .await?;
    let rows = list
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 501)
        .ok_or("invalid canary listing")?;
    if rows[1..]
        .iter()
        .filter(|r| r[0] == session.identity() && r[2] == id.as_str())
        .count()
        != 1
    {
        return Err(stage("canary missing from personal calendar"));
    }
    let detail = session.visible_detail_rows(id).await?;
    if proof["detail"] != detail_hash(detail)? {
        return Err(stage(
            "canary no longer matches the verified private receipt",
        ));
    }
    Ok(Some(
        json!({"created":0,"skipped":1,"private":true,"readback_verified":true,"marker":tag}),
    ))
}

pub(super) async fn run_with(
    accounts: &AccountStore,
    journal: &Journal,
    day: NaiveDate,
    owner: &str,
    generation: &str,
    account: &str,
    marker: uuid::Uuid,
    source: Option<&std::path::Path>,
) -> document_workflow::Result<Value> {
    let session = accounts
        .session_for_account(owner, generation, account)
        .await
        .map_err(|err| stage(format!("Netask login: {err}")))?;
    let compact = marker.simple().to_string();
    let tag = format!("RUST-CALENDAR-{}", &compact[..8]);
    let date = day.format("%Y/%m/%d").to_string();
    let slot = native::key(
        session.identity(),
        json!({"private_deployment_canary":["v1",&compact]}),
    );
    let binding =
        json!({"marker":compact,"day":day.to_string(),"source_sha256":source_hash(source)?});
    {
        let _guard = journal
            .write_lock()
            .await
            .map_err(|_| stage("could not acquire the EIP journal lock"))?;
        if let Some(done) = replay(journal, &session, &slot, &binding, &tag, day).await? {
            return Ok(done);
        }
    }
    let mut row = if let Some(path) = source {
        let db = crate::webui::pool()?.ok_or("canary document database unavailable")?;
        let catalog = OutputCatalog::from_env().await.map_err(|_| {
            stage("could not open the production document catalogue with the configured key/schema")
        })?;
        let mut reviewed = crate::document_jobs::canary::review(
            &db,
            &catalog,
            owner,
            path,
            &compact,
            &day.to_string(),
            || async { session.verify().await.map_err(|_| Error::stale()) },
        )
        .await
        .map_err(|e| stage(e.1))?;
        if reviewed[1].trim().is_empty()
            || !reviewed[11].contains(&tag)
            || reviewed[2].replace('-', "/") != date
            || reviewed[5].replace('-', "/") != date
        {
            return Err(stage("canary source marker or date did not match"));
        }
        if !reviewed[1].contains(&tag) {
            reviewed[1] = format!("{tag} {}", reviewed[1]);
        }
        reviewed
    } else {
        let mut generated: CalendarRow = std::array::from_fn(|_| String::new());
        generated[1] = format!("私人行事曆驗證 {tag}");
        generated[2] = date.clone();
        generated[5] = date;
        generated[9] = "真".into();
        generated[11] = format!("此為系統部署的私人測試行程。{tag}");
        generated[12] = "低".into();
        generated
    };
    row[10] = "真".into();
    let _guard = journal
        .write_lock()
        .await
        .map_err(|_| stage("could not acquire the EIP journal lock"))?;
    if binding["source_sha256"] != json!(source_hash(source)?) {
        return Err(stage("canary source changed"));
    }
    if let Some(done) = replay(journal, &session, &slot, &binding, &tag, day).await? {
        return Ok(done);
    }
    let bytes = document_workflow::export_eip_csv(&[row], 60)?;
    let events = native::verified(journal, &session, &bytes, CsvFormat::NetaskUrlencodedV1)
        .await
        .map_err(|_| stage("canary staging failed"))?;
    let [event] = events.as_slice() else {
        return Err(stage("canary row count differs"));
    };
    let line = event["line"].as_str().ok_or("invalid staged canary")?;
    let mut keys: Vec<String> = serde_json::from_value(event["aliases"].clone())?;
    keys.push(slot.clone());
    let states = journal.statuses(&keys).await?;
    if states.values().any(|v| v != "done") {
        return Err(stage("canary receipt requires review"));
    }
    let snapshot = native::search(&session, vec![line.into()])
        .await
        .map_err(|_| stage("canary preflight unavailable"))?;
    let [seen] = snapshot.as_slice() else {
        return Err(stage("canary preflight ambiguous"));
    };
    if !states.is_empty() {
        return Err(stage("pre-existing receipts do not identify this canary"));
    }
    if seen["status"] != "new" {
        return Err(stage("canary conflicts with existing calendar"));
    }
    session.verify().await?;
    if journal.reserve_event(keys.clone()).await? != "reserved" {
        return Err(stage("canary receipt changed"));
    }
    let (id, _) = session.create_private_event(line).await.map_err(|_|stage("private event update or readback is unconfirmed and the receipt prevents a second write"))?;
    let detail = verify(&session, line, &id).await?;
    let proof = json!({"binding":binding,"id":id,"detail":detail});
    if !journal.reserve_source(&slot, &proof.to_string()).await? {
        return Err(stage("canary proof differs"));
    }
    journal.done(&keys, Some(&id)).await?;
    Ok(json!({"created":1,"skipped":0,"private":true,"readback_verified":true,"marker":tag}))
}
pub(crate) async fn run(
    accounts: &AccountStore,
    day: NaiveDate,
    retire: bool,
) -> document_workflow::Result<()> {
    let owner = env::var("EIP_CANARY_OWNER")?;
    let generation = env::var("EIP_CANARY_GENERATION")?;
    let account = env::var("EIP_CANARY_ACCOUNT")?;
    let marker = uuid::Uuid::parse_str(&env::var("EIP_CANARY_ID")?)?;
    let dsn = env::var("EIP_DATABASE_URL").or_else(|_| env::var("DATABASE_URL"))?;
    let journal = Journal::open(
        &dsn,
        &env::var("EIP_DB_SCHEMA").unwrap_or_else(|_| "eip".into()),
    )?;
    let source = std::env::var_os("EIP_CANARY_SOURCE_PDF").map(std::path::PathBuf::from);
    if retire {
        let session = accounts
            .session_for_account(&owner, &generation, &account)
            .await?;
        let compact = marker.simple().to_string();
        let tag = format!("RUST-CALENDAR-{}", &compact[..8]);
        let slot = native::key(
            session.identity(),
            json!({"private_deployment_canary":["v1",&compact]}),
        );
        let binding = json!({"marker":compact,"day":day.to_string(),"source_sha256":source_hash(source.as_deref())?});
        let _guard = journal.write_lock().await?;
        replay(&journal, &session, &slot, &binding, &tag, day)
            .await?
            .ok_or("verified canary receipt required")?;
        let proof: Value = serde_json::from_str(
            &journal
                .source_manifest(&slot)
                .await?
                .ok_or("missing canary proof")?,
        )?;
        let id = proof["id"].as_str().ok_or("missing event ID")?;
        let detail = session.visible_detail_rows(id).await?;
        if detail_hash(detail.clone())? != proof["detail"] {
            return Err(stage("canary changed"));
        }
        session.remove_private_canary(id, &tag, &detail).await?;
        let day = day.to_string();
        let list = session.visible_calendar_rows(&day, &day).await?;
        let rows = list
            .as_array()
            .filter(|r| !r.is_empty() && r.len() <= 501)
            .ok_or("invalid calendar readback")?;
        if rows[1..].iter().any(|r| {
            r.as_array().is_none_or(|a| a.len() < 3) || r[2] == id || r.to_string().contains(&tag)
        }) {
            return Err(stage("deletion not confirmed"));
        }
        println!("Removed {tag} and verified absence on {day}.");
        return Ok(());
    }
    let result = run_with(
        accounts,
        &journal,
        day,
        &owner,
        &generation,
        &account,
        marker,
        source.as_deref(),
    )
    .await
    .map_err(|e| {
        if let Some(safe) = e.downcast_ref::<Stage>() {
            eprintln!("Private calendar check: {safe}");
        } else {
            eprintln!(
                "Private calendar check could not verify the account, database or EIP response."
            );
        }
        e
    })?;
    println!("{result}");
    Ok(())
}
