//! Reconcile only proven, backed-up workflow events while retaining the manual event.
use crate::{
    calendar_evidence::Event,
    calendar_search::{day, existing, incoming},
    managed_events::normalized,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{DateTime, NaiveDate, NaiveDateTime};
use company_netask::{calendar_wire, decode_calendar_detail};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, sync::LazyLock};

use crate::Result;
mod native;
pub use native::{GuardFuture, reconcile_native};
#[cfg(feature = "python")]
mod python;
#[cfg(feature = "python")]
pub use python::reconcile_managed_calendar;

fn error(e: impl std::fmt::Display) -> Box<dyn std::error::Error + Send + Sync> {
    crate::invalid(&e.to_string())
}
const OFFSET_MISMATCH: &str = "can't compare offset-naive and offset-aware datetimes";
const INCOMPLETE: &str = "人工行程核對回應不完整，未清理。";
static PRINCIPAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Ru\d+$").unwrap());
static OWNER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+$").unwrap());

enum Action<'a> {
    Guard,
    Due,
    Attention,
    Key(&'a str),
    Status(&'a str),
    Statuses(Vec<&'a String>),
    Matches(&'a str),
    Managed(&'a str),
    Unresolved(&'a str),
    State(&'a str, &'a str),
    Detail(&'a str),
    Backup(&'a str, Value),
    Reserve(&'a str),
    Delete {
        id: &'a str,
        original: &'a Value,
        keep: &'a str,
        human: &'a Value,
    },
    List(&'a str),
    Done(&'a str),
}

trait Host: Sync {
    fn call<'a>(&'a self, op: Action<'a>) -> impl Future<Output = Result<Value>> + Send;
    fn download<'a>(
        &'a self,
        event_id: &'a str,
        file: &'a Value,
    ) -> impl Future<Output = Result<Vec<u8>>> + Send;
    async fn guard(&self) -> Result<()> {
        self.call(Action::Guard).await?;
        Ok(())
    }
    async fn detail(&self, event: &str) -> Result<Value> {
        self.call(Action::Detail(event)).await
    }
    async fn set_state(&self, id: &str, state: &str) -> Result<()> {
        self.call(Action::State(id, state)).await?;
        Ok(())
    }
}
#[derive(Deserialize)]
struct Record {
    event_id: String,
    source_key: String,
    value: Provenance,
}
#[derive(Deserialize)]
struct Provenance {
    line: String,
    detail: Value,
    #[serde(default)]
    aliases: Vec<String>,
}
#[derive(Deserialize)]
struct Candidate {
    event: Event,
    #[serde(skip)]
    reported_event: Value,
    event_id: String,
    owner_id: Option<String>,
    #[serde(default)]
    shared: bool,
}
fn stamp(id: &str) -> Option<(bool, NaiveDateTime)> {
    let raw = id.split(';').next()?;
    if let Ok(d) = DateTime::parse_from_rfc3339(&raw.replace(' ', "T")) {
        return Some((true, d.naive_utc()));
    }
    NaiveDateTime::parse_from_str(&raw.replace('T', " "), "%Y-%m-%d %H:%M:%S%.f")
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
        })
        .map(|d| (false, d))
}
fn covers(before: &Value, keep: &Value, identity: &str) -> bool {
    let (Some(a), Some(b), Some(owner)) = (
        before[0][15].as_str(),
        keep[0][15].as_str(),
        keep[0][2].as_str(),
    ) else {
        return false;
    };
    let owner = format!("Ru{owner}");
    let actor = format!("Ru{identity}");
    let mut visible: HashSet<_> = b.split(',').collect();
    visible.extend([actor.as_str(), owner.as_str()]);
    a.split(',')
        .filter(|s| !s.is_empty())
        .chain([actor.as_str()])
        .all(|p| PRINCIPAL.is_match(p) && visible.contains(p))
}
fn empty(v: &Value) -> bool {
    v.is_null() || v == "" || v == 0 || v == false
}
fn flag(v: &Value) -> bool {
    v == "" || v == "0" || v == 0
}
fn ordinary(detail: &Value, files: &Value, removable: bool) -> bool {
    let row = &detail[0];
    [6, 7].iter().all(|&i| empty(&row[i]))
        && [22, 23, 33].iter().all(|&i| flag(&row[i]))
        && (!removable || flag(&row[17]))
        && detail.as_array().unwrap().len() == 2 + files["attachments"].as_array().unwrap().len()
}
fn snapshot(detail: &Value) -> Result<Event> {
    let row = detail[0]
        .as_array()
        .filter(|r| r.len() >= 43)
        .ok_or_else(|| error(INCOMPLETE))?;
    existing(row, day(&row[9]).map_err(error)?).map_err(error)
}
fn kept_only(rows: &Value, date: &str, removed: &str, kept: &str) -> Result<bool> {
    let list = rows
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= 501)
        .ok_or_else(|| error("清理後行程清單不完整，請核對；未重送。"))?;
    let mut seen = HashSet::new();
    for v in &list[1..] {
        let r = v
            .as_array()
            .filter(|a| matches!(a.len(), 20 | 21))
            .ok_or_else(|| error(INCOMPLETE))?;
        let scalar = |x: &Value| -> Option<String> {
            x.as_str()
                .map(str::to_owned)
                .or_else(|| x.as_i64().map(|v| v.to_string()))
        };
        let id = scalar(&r[2]).unwrap_or_default();
        if day(&r[7]).map_err(error)? != date
            || !OWNER.is_match(&scalar(&r[0]).unwrap_or_default())
            || id.is_empty()
            || r[2].as_i64() == Some(0)
            || !seen.insert(id)
        {
            return Err(error("清理後行程清單無法核對，請核對；未重送。"));
        }
    }
    Ok(seen.contains(kept) && !seen.contains(removed))
}
impl Record {
    async fn completed(&self, host: &impl Host) -> Result<bool> {
        let keys: Vec<_> = std::iter::once(&self.source_key)
            .chain(&self.value.aliases)
            .collect();
        let states = host.call(Action::Statuses(keys)).await?;
        Ok(states[&self.source_key] == "done"
            && states
                .as_object()
                .is_some_and(|map| map.values().all(|v| v != "unknown")))
    }
    async fn select(&self, host: &impl Host, source: &Event) -> Result<Option<Candidate>> {
        let result = host.call(Action::Matches(&self.value.line)).await?;
        let matches = result
            .as_array()
            .filter(|v| v.len() == 1)
            .ok_or_else(|| error(INCOMPLETE))?;
        let candidates = &matches[0]["review_context"]["candidates"];
        let candidates = if candidates.is_null() {
            &[][..]
        } else {
            candidates
                .as_array()
                .ok_or_else(|| error(INCOMPLETE))?
                .as_slice()
        };
        let mut unproven = false;
        let mut manual: Vec<Candidate> = Vec::new();
        for raw in candidates {
            let mut c: Candidate =
                serde_json::from_value(raw.clone()).map_err(|_| error(INCOMPLETE))?;
            // The confirmed Detail must reproduce the entire reviewed snapshot, including its shape.
            c.reported_event = raw["event"].clone();
            if !source.same_schedule(&c.event)
                || host.call(Action::Managed(&c.event_id)).await? == true
            {
                continue;
            }
            let Some(owner) = c.owner_id.as_ref().filter(|s| !s.is_empty()) else {
                unproven = true;
                continue;
            };
            if host.call(Action::Unresolved(owner)).await? == true {
                unproven = true;
                continue;
            }
            if source.manual_preferred(&c.event) {
                manual.push(c);
                continue;
            }
            if let (Some((a, old)), Some((b, new))) = (stamp(&self.event_id), stamp(&c.event_id)) {
                if a != b {
                    return Err(error(OFFSET_MISMATCH));
                }
                // datetime.fromisoformat, used for stored EIP creation times, has microsecond precision.
                if new.and_utc().timestamp_micros() > old.and_utc().timestamp_micros() {
                    manual.push(c);
                } else {
                    unproven = true;
                }
            }
        }
        if manual.is_empty() {
            host.set_state(&self.event_id, if unproven { "review" } else { "ready" })
                .await?;
            return Ok(None);
        }
        for (i, c) in manual.iter().enumerate() {
            if manual[i + 1..].iter().any(|other| {
                !c.event.compatible(&other.event) || !c.event.clock_compatible(&other.event)
            }) {
                host.set_state(&self.event_id, "review").await?;
                return Ok(None);
            }
        }
        Ok(manual
            .into_iter()
            .min_by(|a, b| (!a.shared, &a.event_id).cmp(&(!b.shared, &b.event_id))))
    }
    async fn reconcile(&self, host: &impl Host, owner: &str, key: &str) -> Result<bool> {
        let fields = calendar_wire::validate(&self.value.line, owner).map_err(error)?;
        let source = incoming(&fields).map_err(error)?;
        let Some(choice) = self.select(host, &source).await? else {
            return Ok(false);
        };
        host.guard().await?;
        let id = &self.event_id;
        let keep = &choice.event_id;
        let before = host.detail(id).await?;
        let retained = host.detail(keep).await?;
        let original = normalized(before.clone()).map_err(error)?;
        let human = normalized(retained.clone()).map_err(error)?;
        if before[0][2] != owner
            || retained[0][0] != *keep
            || original != normalized(self.value.detail.clone()).map_err(error)?
        {
            host.set_state(id, "review").await?;
            return Ok(false);
        }
        let files = decode_calendar_detail(before.as_array().ok_or_else(|| error(INCOMPLETE))?, id)
            .map_err(|_| error("EIP 行程詳細資料格式不符。"))?;
        let retained_files =
            decode_calendar_detail(retained.as_array().ok_or_else(|| error(INCOMPLETE))?, keep)
                .map_err(|_| error("EIP 行程詳細資料格式不符。"))?;
        let kept_event = snapshot(&retained)?;
        if !ordinary(&before, &files, true)
            || !ordinary(&retained, &retained_files, false)
            || !covers(&before, &retained, owner)
            || retained[0][2].as_str() != choice.owner_id.as_deref()
            || !snapshot(&before)?.same_schedule(&kept_event)
            || serde_json::to_value(&kept_event).map_err(error)? != choice.reported_event
        {
            host.set_state(id, "review").await?;
            return Ok(false);
        }
        let mut backups = Vec::new();
        let mut total = 0;
        for file in files["attachments"].as_array().unwrap() {
            host.guard().await?;
            let payload = host.download(id, file).await?;
            if payload.is_empty() || payload.len() > 50_000_000 {
                return Err(error("行程附件備份超出範圍，未清理。"));
            }
            total += payload.len();
            if total > 100_000_000 {
                return Err(error("行程附件備份總量過大，未清理。"));
            }
            backups.push(json!({"name":file["name"],"sha256":format!("{:x}",Sha256::digest(&payload)),"data_base64":STANDARD.encode(payload)}));
        }
        host.call(Action::Backup(id,json!({"contract":"manual-supersession-v1","removed":original,"retained":human,"files":backups}))).await?;
        host.guard().await?;
        if normalized(host.detail(id).await?).map_err(error)? != original
            || normalized(host.detail(keep).await?).map_err(error)? != human
            || !self.completed(host).await?
        {
            host.set_state(id, "review").await?;
            return Ok(false);
        }
        host.guard().await?;
        if host.call(Action::Reserve(key)).await? != "reserved" {
            return Err(error("行程清理結果不明，請人工核對；未重送。"));
        }
        host.set_state(id, "deleting").await?;
        host.guard().await?;
        host.call(Action::Delete {
            id,
            original: &original,
            keep,
            human: &human,
        })
        .await?;
        let visible = host.call(Action::List(&source.start_date)).await?;
        if !kept_only(&visible, &source.start_date, id, keep)?
            || normalized(host.detail(keep).await?).map_err(error)? != human
        {
            return Err(error("行程刪除結果不明，請人工核對；未重送。"));
        }
        host.call(Action::Done(key)).await?;
        host.set_state(id, "deleted").await?;
        Ok(true)
    }
}
async fn run(host: &impl Host, owner: &str) -> Result<Value> {
    host.guard().await?;
    let records: Vec<Record> =
        serde_json::from_value(host.call(Action::Due).await?).map_err(|_| error(INCOMPLETE))?;
    let (mut checked, mut removed) = (0, 0);
    for record in records {
        host.guard().await?;
        let key = host.call(Action::Key(&record.event_id)).await?;
        let key = key.as_str().ok_or_else(|| error(INCOMPLETE))?;
        if !host.call(Action::Status(key)).await?.is_null() || !record.completed(host).await? {
            host.set_state(&record.event_id, "review").await?;
            continue;
        }
        checked += 1;
        if record.reconcile(host, owner, key).await? {
            removed += 1;
        }
    }
    Ok(
        json!({"checked":checked,"removed":removed,"needs_review":host.call(Action::Attention).await?}),
    )
}
