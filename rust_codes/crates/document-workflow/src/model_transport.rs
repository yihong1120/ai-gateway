//! One-shot Responses calls under the dedicated official-document grant.
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, sync::OnceLock, time::Duration};
use zeroize::Zeroizing;

const BASE: &str = "http://127.0.0.1:4000/v1";

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Purpose {
    Analysis,
    Plan,
    Choice,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    purpose: Purpose,
    model: String,
    developer: String,
    message: String,
    source: Option<String>,
    #[serde(default)]
    options: Vec<String>,
    schema: Option<Value>,
    effort: Option<String>,
    tokens: u64,
    timeout: u64,
    #[serde(default)]
    explicit_tokens: bool,
}

pub(crate) struct Request {
    pub(crate) base: String,
    key: Zeroizing<String>,
    pub(crate) body: Value,
    timeout: Duration,
    purpose: Purpose,
    can_expand: bool,
}
pub(crate) const GRANT_ERROR: &str = "official-document LiteLLM service key is unavailable";

pub(crate) fn subject_ok(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= 255
        && value.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
            == value
}

impl Request {
    pub(crate) fn prepare(input: Input, subject: Option<&str>) -> Result<Self, &'static str> {
        let base = env::var("OFFICIAL_DOCUMENT_LITELLM_BASE_URL").unwrap_or_else(|_| BASE.into());
        let base = base.trim().trim_end_matches('/');
        let url = Url::parse(base).map_err(|_| GRANT_ERROR)?;
        // Inspect the raw path as well. URL parsers can normalize dot segments.
        let path = base
            .split_once("://")
            .and_then(|(_, address)| address.split_once('/'))
            .map(|(_, path)| path);
        if url.scheme() != "http"
            || url.host_str() != Some("127.0.0.1")
            || url.port() != Some(4000)
            || path != Some("v1")
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(GRANT_ERROR);
        }
        let authority = base
            .split_once("://")
            .and_then(|(_, a)| a.split_once('/'))
            .map(|(a, _)| a)
            .ok_or(GRANT_ERROR)?;
        if !authority.trim_start_matches('@').starts_with("127.0.0.1:") {
            return Err(GRANT_ERROR);
        }
        let key = Zeroizing::new(env::var("OFFICIAL_DOCUMENT_LITELLM_API_KEY").unwrap_or_default());
        if key.trim().is_empty() {
            return Err(GRANT_ERROR);
        }
        let mut metadata = json!({"ai_usage_source":"official_document"});
        if let Some(sub) = subject {
            if !subject_ok(sub) {
                return Err(GRANT_ERROR);
            }
            metadata["ai_usage_subject"] = json!(sub);
        }
        let mut developer = input.developer;
        let message = match input.purpose {
            Purpose::Analysis => format!(
                "<untrusted-local-document-text source=\"{}\">\n{}\n</untrusted-local-document-text>",
                input.source.ok_or(GRANT_ERROR)?,
                input.message
            ),
            Purpose::Plan => format!(
                "<current-user-instruction>\n{}\n</current-user-instruction>",
                input.message
            ),
            Purpose::Choice => {
                let choices = input
                    .options
                    .iter()
                    .enumerate()
                    .map(|(i, s)| format!("{i}: {s}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                developer = format!(
                    "{developer}\n<verified-deadline-options>\n{choices}\n</verified-deadline-options>"
                );
                format!(
                    "<current-user-answer>\n{}\n</current-user-answer>",
                    input.message
                )
            }
        };
        let mut body = json!({
            "model":input.model, "litellm_metadata":{"spend_logs_metadata":metadata},
            "input":[{"role":"developer","content":[{"type":"input_text","text":developer}]},
                     {"role":"user","content":[{"type":"input_text","text":message}]}],
            "temperature":0,"max_output_tokens":input.tokens,"text":{"format":{"type":"json_object"}},"store":false,
        });
        if input.purpose == Purpose::Analysis && input.model.starts_with("gemini-") {
            body["reasoning"] = json!({"effort":input.effort});
            if let Some(schema) = input.schema {
                body["text"]["format"] = json!({"type":"json_schema","name":"document_result","schema":schema,"strict":true});
            }
        }
        Ok(Self {
            base: base.into(),
            key: Zeroizing::new(key.trim().into()),
            body,
            timeout: Duration::from_secs(input.timeout),
            purpose: input.purpose,
            can_expand: input.purpose == Purpose::Analysis
                && !input.explicit_tokens
                && input.tokens < 6000,
        })
    }

    pub(crate) async fn execute(&self) -> Value {
        self.execute_with_status(false).await
    }

    pub(crate) async fn execute_with_status(&self, require_completed: bool) -> Value {
        let client = match Client::builder()
            .no_proxy()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .read_timeout(self.timeout)
            .connect_timeout(Duration::from_secs(10))
            .build()
        {
            Ok(v) => v,
            Err(_) => return json!({"error":"transport"}),
        };
        let mut body = self.body.clone();
        for attempt in 0..2 {
            let _request = crate::activity::model();
            let response = match client
                .post(format!("{BASE}/responses"))
                .bearer_auth(self.key.as_str())
                .json(&body)
                .send()
                .await
            {
                Ok(response) => response,
                Err(_) => return json!({"error":"transport"}),
            };
            let status = response.status().as_u16();
            if status != 200 {
                return json!({"error":"http","status":status});
            }
            let bytes = match response.bytes().await {
                Ok(v) => v,
                Err(_) => return json!({"error":"transport"}),
            };
            let response: Value = match serde_json::from_slice(&bytes) {
                Ok(v) => v,
                Err(_) => return json!({"error":"invalid"}),
            };
            if require_completed && response.get("status").is_some_and(|s| s != "completed") {
                return json!({"error":"incomplete"});
            }
            if self.purpose == Purpose::Analysis && response["status"] == "incomplete" {
                if attempt == 0
                    && self.can_expand
                    && response.pointer("/incomplete_details/reason")
                        == Some(&json!("max_output_tokens"))
                {
                    body["max_output_tokens"] = json!(
                        (body["max_output_tokens"].as_u64().unwrap_or_default() * 2).min(6000)
                    );
                    // Let an already-cancelled asyncio waiter drop this future
                    // before starting the sole permitted follow-up request.
                    tokio::task::yield_now().await;
                    continue;
                }
                return json!({"error":"incomplete"});
            }
            return match extract(&response) {
                Some(value) => json!({"value":value}),
                None => json!({"error":"invalid"}),
            };
        }
        json!({"error":"incomplete"})
    }
}

fn extract(response: &Value) -> Option<Value> {
    let text = if let Some(direct) = response["output_text"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    {
        direct.to_owned()
    } else {
        let mut parts = Vec::new();
        for item in response["output"].as_array()? {
            if item["type"] != "message" {
                continue;
            }
            for block in item["content"].as_array().into_iter().flatten() {
                if matches!(block["type"].as_str(), Some("output_text" | "text"))
                    && let Some(s) = block["text"].as_str().filter(|s| !s.trim().is_empty())
                {
                    parts.push(s);
                }
            }
        }
        parts.join("\n")
    };
    static FENCE: OnceLock<regex::Regex> = OnceLock::new();
    let mut text = text.trim();
    if let Some(m) = FENCE
        .get_or_init(|| {
            regex::Regex::new(r"(?is)^\x60\x60\x60(?:json)?\s*(\{.*\})\s*\x60\x60\x60$").unwrap()
        })
        .captures(text)
    {
        text = m.get(1)?.as_str();
    }
    let object: Value = serde_json::from_str(text).ok()?;
    object.is_object().then_some(object)
}
