use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

pub fn timestamp(v: &Value) -> Option<DateTime<Utc>> {
    let raw = v.as_str()?.trim().replace(' ', "T");
    let ts = DateTime::parse_from_rfc3339(&raw)
        .ok()
        .map(|t| t.to_utc())
        .or_else(|| {
            NaiveDateTime::parse_from_str(&raw, "%Y-%m-%dT%H:%M:%S%.f")
                .ok()
                .map(|t| t.and_utc())
        })
        .or_else(|| {
            NaiveDate::parse_from_str(&raw, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
                .map(|t| t.and_utc())
        })?;
    DateTime::from_timestamp_micros(ts.timestamp_micros())
}

pub fn count(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .or_else(|| {
            v.as_f64()
                .filter(|f| f.trunc() >= 0.0 && f.trunc() < u64::MAX as f64)
                .map(|f| f as u64)
        })
}

fn amount(v: &Value) -> Decimal {
    let raw = v
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string());
    raw.parse()
        .or_else(|_| Decimal::from_scientific(&raw))
        .unwrap_or_default()
        .max(Decimal::ZERO)
}

pub fn money(v: Decimal) -> f64 {
    v.round_dp(6).to_f64().unwrap_or_default()
}

pub fn budget(limit: Decimal, used: Decimal) -> Value {
    json!({"limit_usd":money(limit),"used_usd":money(used),"remaining_usd":money((limit-used).max(Decimal::ZERO)),"is_exhausted":used>=limit})
}

fn label(row: &Value, key: &str, alternate: &str, limit: usize) -> String {
    let v = match &row[key] {
        Value::Null => &row[alternate],
        Value::String(s) if s.is_empty() => &row[alternate],
        v => v,
    };
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .chars()
        .take(limit)
        .collect()
}

pub struct Accounting<'a> {
    row: &'a Value,
    metadata: Cow<'a, Value>,
    document: bool,
}

impl<'a> Accounting<'a> {
    pub fn new(row: &'a Value, document_key: &str) -> Self {
        let metadata = match row["metadata"].as_str() {
            Some(s) => Cow::Owned(serde_json::from_str(s).unwrap_or_default()),
            None => Cow::Borrowed(&row["metadata"]),
        };
        Self {
            row,
            metadata,
            document: !document_key.is_empty() && row["api_key"] == document_key,
        }
    }

    pub fn billed_owner(&self) -> Option<&str> {
        self.row["end_user"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
    }

    pub fn owner(&self) -> Option<&str> {
        self.billed_owner().or_else(|| {
            let meta = &self.metadata["spend_logs_metadata"];
            if self.document && meta["ai_usage_source"] == "official_document" {
                meta["ai_usage_subject"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.trim() == *s && s.chars().count() <= 255)
            } else {
                None
            }
        })
    }

    pub fn source(&self) -> &'static str {
        if self.document {
            return "official_document";
        }
        if self.metadata["spend_logs_metadata"]["ai_usage_source"] == "company_agent" {
            return "company_agent";
        }
        match self.metadata["user_api_key_alias"].as_str() {
            Some("openwebui-backend") => "openwebui",
            Some(s) if s.starts_with("company-ai-production-") => "company_ai",
            _ => "unknown",
        }
    }

    pub fn category(&self) -> &'static str {
        if matches!(
            self.row["call_type"].as_str(),
            Some(
                "/health"
                    | "/health/liveliness"
                    | "/health/readiness"
                    | "/v1/models"
                    | "/models"
                    | "/spend/logs/v2"
            )
        ) {
            return "system_operation";
        }
        if self.document {
            return "document_service";
        }
        if self.owner().is_some() {
            return "identity_not_linked";
        }
        match self.row["status"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| self.metadata["status"].as_str())
        {
            Some("failure" | "failed" | "error") => "failed_request",
            _ => "missing_identity",
        }
    }
}

#[derive(Clone, Default)]
pub struct Totals {
    pub requests: u64,
    local: u64,
    prompt: u64,
    completion: u64,
    cache: u64,
    pub tokens: u64,
    pub spend: Decimal,
}

impl Totals {
    pub fn add(&mut self, other: &Self) {
        self.requests += other.requests;
        self.local += other.local;
        self.prompt += other.prompt;
        self.completion += other.completion;
        self.cache += other.cache;
        self.tokens += other.tokens;
        self.spend += other.spend;
    }

    fn usage(&self) -> Value {
        json!({"prompt_tokens":self.prompt,"completion_tokens":self.completion,"cache_read_input_tokens":self.cache,"total_tokens":self.tokens,"spend_usd":money(self.spend)})
    }

    pub fn totals(&self) -> Value {
        let mut v = self.usage();
        v["requests"] = json!(self.requests);
        v["local_requests"] = json!(self.local);
        v["cloud_requests"] = json!(self.requests - self.local);
        v
    }
}

pub struct Fact {
    pub units: Totals,
    pub started: DateTime<Utc>,
    pub model: String,
    pub provider: String,
    pub source: &'static str,
    pub billed: bool,
}

impl Fact {
    pub fn new(
        row: &Value,
        started: DateTime<Utc>,
        locals: &HashSet<String>,
        account: &Accounting,
    ) -> Self {
        let model = label(row, "model_group", "model", 200);
        let provider = label(row, "custom_llm_provider", "provider", 80);
        let provider_lower = provider.to_lowercase();
        let base = row["api_base"].as_str().unwrap_or("").to_lowercase();
        let local = locals.contains(&model)
            || ["ollama", "tabby", "exllama"]
                .iter()
                .any(|v| provider_lower.starts_with(v))
            || ["http://127.0.0.1", "http://localhost", "http://[::1]"]
                .iter()
                .any(|v| base.starts_with(v));
        let prompt = count(&row["prompt_tokens"]).unwrap_or(0);
        let completion = count(&row["completion_tokens"]).unwrap_or(0);
        let units = Totals {
            requests: 1,
            local: local as u64,
            prompt,
            completion,
            cache: count(&row["cache_read_input_tokens"]).unwrap_or(0),
            tokens: count(&row["total_tokens"]).unwrap_or(prompt.saturating_add(completion)),
            spend: amount(&row["spend"]),
        };
        Self {
            units,
            started,
            model,
            provider,
            source: account.source(),
            billed: account.billed_owner().is_some(),
        }
    }

    pub fn record(&self) -> Value {
        let mut record = self.units.usage();
        let precision = if self.started.timestamp_subsec_micros() == 0 {
            SecondsFormat::Secs
        } else {
            SecondsFormat::Micros
        };
        record["started_at"] = json!(self.started.to_rfc3339_opts(precision, true));
        record["model"] = json!(self.model);
        record["provider"] = json!(self.provider);
        record["source"] = json!(self.source);
        record["is_local"] = json!(self.units.local == 1);
        record["billing_scope"] = json!(if self.billed { "user" } else { "service" });
        record
    }
}

#[derive(Default)]
pub struct Models {
    // Keep insertion order for ties in the public sort, as Python does.
    indices: HashMap<(String, String, bool), usize>,
    rows: Vec<((String, String, bool), Totals)>,
}

impl Models {
    pub fn add(&mut self, fact: &Fact) {
        let key = (
            fact.model.clone(),
            fact.provider.clone(),
            fact.units.local == 1,
        );
        let index = *self.indices.entry(key.clone()).or_insert_with(|| {
            self.rows.push((key, Totals::default()));
            self.rows.len() - 1
        });
        self.rows[index].1.add(&fact.units)
    }

    pub fn render(mut self) -> Vec<Value> {
        self.rows.sort_by(|((a, b, _), left), ((d, e, _), right)| {
            money(right.spend)
                .total_cmp(&money(left.spend))
                .then_with(|| right.requests.cmp(&left.requests))
                .then_with(|| a.to_lowercase().cmp(&d.to_lowercase()))
                .then_with(|| b.to_lowercase().cmp(&e.to_lowercase()))
        });
        self.rows
            .into_iter()
            .map(|((name, provider, local), total)| {
                let mut v = total.usage();
                v["model"] = json!(name);
                v["provider"] = json!(provider);
                v["is_local"] = json!(local);
                v["requests"] = json!(total.requests);
                v
            })
            .collect()
    }
}

pub struct Ledger {
    total: Totals,
    models: Models,
    records: Vec<(DateTime<Utc>, Value)>,
    limit: usize,
}

impl Ledger {
    pub fn new(limit: usize) -> Self {
        Self {
            total: Totals::default(),
            models: Models::default(),
            records: Vec::new(),
            limit,
        }
    }
    pub fn add(
        &mut self,
        row: &Value,
        started: DateTime<Utc>,
        locals: &HashSet<String>,
        document_key: &str,
    ) {
        let fact = Fact::new(row, started, locals, &Accounting::new(row, document_key));
        self.total.add(&fact.units);
        self.models.add(&fact);
        let i = self.records.partition_point(|(t, _)| *t >= started);
        if i < self.limit {
            self.records.insert(i, (started, fact.record()));
            self.records.truncate(self.limit)
        }
    }

    pub fn finish(self, period: Value, limit: Decimal) -> Value {
        let records = self.records.into_iter().map(|(_, v)| v).collect::<Vec<_>>();
        json!({"period":period,"budget":budget(limit,self.total.spend),"totals":self.total.totals(),"models":self.models.render(),"records_truncated":records.len()<self.total.requests as usize,"records":records,"record_count":self.total.requests})
    }
}
