use crate::aggregate::{Ledger, count, timestamp};
use chrono::{SecondsFormat, TimeZone, Utc};
use chrono_tz::Tz;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::{collections::HashSet, env, time::Duration};

pub enum ReadError {
    Unavailable,
    Incomplete,
}

pub struct DailyReader {
    pub client: reqwest::Client,
    pub endpoint: String,
    pub reader: String,
    pub zone: Tz,
    pub local: HashSet<String>,
    pub budget: Decimal,
    pub document_key: String,
    pub max_pages: u32,
    pub page_size: u32,
}
impl DailyReader {
    /// WebUI has its own restricted spend-log key, budget and ten-page completion limit.
    pub fn webui() -> Result<Option<Self>, &'static str> {
        let reader = env::var("LITELLM_USAGE_READER_KEY").unwrap_or_default();
        if reader.is_empty() {
            return Ok(None);
        }
        let base = reqwest::Url::parse(
            &env::var("LITELLM_USAGE_BASE_URL").unwrap_or_else(|_| "http://127.0.0.1:4000".into()),
        )
        .map_err(|_| "invalid WebUI reader endpoint")?;
        if !matches!(base.scheme(), "https" | "http")
            || base.host().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err("invalid WebUI reader endpoint");
        }
        let budget = env::var("LITELLM_DAILY_BUDGET_USD")
            .unwrap_or_else(|_| "4.00".into())
            .parse::<Decimal>()
            .map_err(|_| "invalid WebUI daily budget")?;
        if budget <= Decimal::ZERO || budget > Decimal::from(100000) {
            return Err("invalid WebUI daily budget");
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| "invalid WebUI usage client")?;
        Ok(Some(Self {
            client,
            reader,
            endpoint: format!("{}/spend/logs/v2", base.as_str().trim_end_matches('/')),
            zone: chrono_tz::Asia::Taipei,
            budget,
            local: env::var("AI_USAGE_LOCAL_MODEL_NAMES")
                .unwrap_or_else(|_| "qwen3.5-35b-a3b,gpt-oss-20b".into())
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            document_key: String::new(),
            page_size: 1000,
            max_pages: 10,
        }))
    }
    pub async fn fetch(&self, who: &str, limit: usize) -> Result<Value, ReadError> {
        let day = Utc::now().with_timezone(&self.zone).date_naive();
        let midnight = |d: chrono::NaiveDate| {
            self.zone
                .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
                .earliest()
                .ok_or(ReadError::Unavailable)
        };
        let start = midnight(day)?;
        let end = midnight(day.succ_opt().ok_or(ReadError::Unavailable)?)?;
        let period = json!({"date":day,"timezone":self.zone.name(),"started_at":start.to_rfc3339_opts(SecondsFormat::Secs,true),"reset_at":end.to_rfc3339_opts(SecondsFormat::Secs,true)});
        let mut ledger = Ledger::new(limit);
        for page in 1..=self.max_pages {
            let params = [
                (
                    "start_date",
                    start.to_utc().format("%Y-%m-%d %H:%M:%S").to_string(),
                ),
                (
                    "end_date",
                    end.to_utc().format("%Y-%m-%d %H:%M:%S").to_string(),
                ),
                ("page", page.to_string()),
                ("page_size", self.page_size.to_string()),
                ("sort_by", "startTime".into()),
                ("sort_order", "asc".into()),
                ("end_user", who.to_owned()),
            ];
            let response = self
                .client
                .get(&self.endpoint)
                .bearer_auth(&self.reader)
                .header("accept", "application/json")
                .query(&params)
                .send()
                .await
                .map_err(|_| ReadError::Unavailable)?;
            if !response.status().is_success() {
                return Err(ReadError::Unavailable);
            }
            let payload: Value = response.json().await.map_err(|_| ReadError::Unavailable)?;
            if payload["total_is_capped"] == true {
                return Err(ReadError::Incomplete);
            }
            let rows = payload["data"].as_array().ok_or(ReadError::Unavailable)?;
            for row in rows.iter().filter(|v| v.is_object()) {
                if row["end_user"].as_str().ok_or(ReadError::Unavailable)? != who {
                    continue;
                }
                let ts = timestamp(
                    row.get("startTime")
                        .filter(|v| !v.is_null() && **v != "")
                        .unwrap_or(&row["start_time"]),
                )
                .ok_or(ReadError::Unavailable)?;
                if ts >= start.to_utc() && ts < end.to_utc() {
                    ledger.add(row, ts, &self.local, &self.document_key)
                }
            }
            let done = if let Some(pages) = count(&payload["total_pages"]) {
                if pages > u64::from(self.max_pages) {
                    return Err(ReadError::Incomplete);
                }
                u64::from(page) >= pages.max(1)
            } else {
                rows.len() < self.page_size as usize
            };
            if done {
                return Ok(ledger.finish(period, self.budget));
            }
        }
        Err(ReadError::Incomplete)
    }
}

/// Render the human-facing WebUI daily quota without exposing account IDs or raw spend rows.
pub fn render(data: &Value) -> String {
    fn money(v: &Value) -> Decimal {
        v.to_string().parse().unwrap_or_default()
    }
    fn grouped(n: u64) -> String {
        let raw = n.to_string();
        let mut out = String::new();
        for (i, ch) in raw.char_indices() {
            if i > 0 && (raw.len() - i) % 3 == 0 {
                out.push(',')
            }
            out.push(ch)
        }
        out
    }
    let period = &data["period"];
    let budget = &data["budget"];
    let totals = &data["totals"];
    let zone = period["timezone"].as_str().unwrap_or("");
    let reset = chrono::DateTime::parse_from_rfc3339(period["reset_at"].as_str().unwrap_or(""))
        .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default();
    let models = data["models"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut lines = vec![
        "## 我的今日 AI 額度".into(),
        format!(
            "- 統計區間：{} 00:00–現在（{zone}）",
            period["date"].as_str().unwrap_or("")
        ),
        format!(
            "- 已使用額度：**US${:.6} / US${:.2}**",
            money(&budget["used_usd"]),
            money(&budget["limit_usd"])
        ),
        format!("- 剩餘額度：**US${:.6}**", money(&budget["remaining_usd"])),
        format!("- 下次重設：{reset}（{zone}）"),
    ];
    for (local, name, key) in [
        (false, "雲端", "cloud_requests"),
        (true, "本地", "local_requests"),
    ] {
        let selected = models.iter().filter(|m| m["is_local"] == local);
        let (tokens, spend) = selected.fold((0, Decimal::ZERO), |(t, s), m| {
            (
                t + m["total_tokens"].as_u64().unwrap_or(0),
                s + money(&m["spend_usd"]),
            )
        });
        lines.push(format!(
            "- {name}模型：{} 次、{} tokens、US${spend:.6}",
            totals[key].as_u64().unwrap_or(0),
            grouped(tokens)
        ));
    }
    lines.extend([String::new(), "### 模型明細".into()]);
    for m in models {
        let kind = if m["is_local"] == true {
            "本地"
        } else {
            "雲端"
        };
        lines.push(format!(
            "- {}（{kind}）：{} 次、{} tokens、US${:.6}",
            m["model"].as_str().unwrap_or(""),
            m["requests"].as_u64().unwrap_or(0),
            grouped(m["total_tokens"].as_u64().unwrap_or(0)),
            money(&m["spend_usd"])
        ));
    }
    if models.is_empty() {
        lines.push("- 今天尚無可歸屬於你的模型請求。".into())
    }
    lines.extend([String::new(),"> 這個入口只讀取目前登入者的 Keycloak 身分，不會顯示聊天內容、OIDC subject 或其他使用者資料。".into()]);
    lines.join("\n")
}
