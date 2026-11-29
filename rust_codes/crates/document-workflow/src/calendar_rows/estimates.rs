//! Calculate owner-specific dates after reading the original EIP flow detail.
use super::text;
use crate::{Result, dates, invalid, source_dates};
use chrono::{Datelike, Days, Utc};
use serde_json::{Value, json};

pub(super) struct DatePolicy {
    pub(super) today: String,
    pub(super) receipt: Option<String>,
    pub(super) tracking: bool,
    issued: String,
}

impl DatePolicy {
    pub(super) fn new(doc: &Value, detail: &Value, tracking: bool) -> Result<Self> {
        let today = chrono::DateTime::<Utc>::from(std::time::SystemTime::now())
            .with_timezone(&chrono_tz::Asia::Taipei)
            .date_naive()
            .to_string();
        let issued = text(&doc["issued"], "gregorian").replace('/', "-");
        let field = |label: &str| {
            detail["fields"]
                .as_array()?
                .iter()
                .find(|v| v["label"] == label)?["value"]
                .as_str()
        };
        let received = field("收文日期").and_then(dates::form_date);
        let receipt = dates::receipt_anchor(
            received.as_deref(),
            field("發文字號").unwrap_or(""),
            text(doc, "reference_number"),
            &issued,
            &today,
        )
        .map_err(invalid)?;
        Ok(Self {
            today,
            issued,
            receipt,
            tracking,
        })
    }

    pub(super) fn tracking(&self, event: &mut Value, quote: &str) -> Result<Option<Value>> {
        if event["assignment"]["date_basis"] != "unspecified" {
            return Ok(None);
        }
        let suggestion = &event["assignment"]["tracking_reminder"];
        if !self.tracking
            || ["start_date", "end_date", "start_time", "end_time"]
                .iter()
                .any(|k| !event[k].is_null())
            || source_dates::has_literal_event_day(quote)?
            || dates::contains_relative_period(quote)?
        {
            return Err(invalid("無明確排程或追蹤依據。"));
        }
        let days = suggestion["days_after_anchor"]
            .as_u64()
            .filter(|v| *v > 0)
            .ok_or_else(|| invalid("追蹤間隔無效。"))?;
        let reason = text(suggestion, "reason").trim();
        if reason.is_empty() || reason.chars().count() > 160 || reason.chars().any(|c| c < ' ') {
            return Err(invalid("追蹤理由無效。"));
        }
        let (anchor, source) = self.receipt.as_deref().map_or(
            (self.issued.as_str(), "公文發文日期（收文日未確認）"),
            |day| (day, "EIP 收文日期"),
        );
        let reminder = dates::parse_date(anchor)
            .map_err(invalid)?
            .checked_add_days(Days::new(days))
            .filter(|d| (1..=9999).contains(&d.year()))
            .ok_or_else(|| invalid("追蹤日期超出範圍。"))?
            .to_string();
        let proof = json!({"estimated":true,"kind":"tracking_reminder","anchor_date":anchor,"anchor_source":source,
            "days_after_anchor":days,"reminder_date":reminder,"reason":reason,"receipt_date_recorded":self.receipt.is_some()});
        event["start_date"] = json!(reminder);
        event["evidence_spans"]["start_date"] = event["evidence_spans"]["action"].clone();
        event["tentative_schedule"] = Value::Null;
        Ok(Some(proof))
    }
}
