use super::Route;
use anyhow::{anyhow, ensure, Context, Result};
use reqwest::{redirect::Policy, Client, Url};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug)]
pub struct GatewayStatus(reqwest::StatusCode);
impl std::fmt::Display for GatewayStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "model returned HTTP {}", self.0)
    }
}
impl std::error::Error for GatewayStatus {}
impl GatewayStatus {
    pub fn rate_limited(&self) -> bool {
        self.0 == reqwest::StatusCode::TOO_MANY_REQUESTS
    }
}

pub struct ClientModel {
    client: Client,
    endpoint: Url,
    key: String,
}

impl ClientModel {
    pub fn new(base: &str, key: String) -> Result<Self> {
        ensure!(
            !key.trim().is_empty() && !key.chars().any(char::is_whitespace),
            "a caller-owned API key is required"
        );
        let mut endpoint = Url::parse(base).context("invalid model base URL")?;
        ensure!(
            matches!(endpoint.scheme(), "https" | "http")
                && endpoint.host().is_some()
                && endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.query().is_none()
                && endpoint.fragment().is_none(),
            "invalid model base URL"
        );
        ensure!(
            endpoint.scheme() == "https"
                || endpoint
                    .host_str()
                    .is_some_and(|h| matches!(h, "127.0.0.1" | "localhost" | "[::1]")),
            "HTTP model endpoints must use loopback"
        );
        let path = format!("{}/chat/completions", endpoint.path().trim_end_matches('/'));
        endpoint.set_path(&path);
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Self {
            client,
            endpoint,
            key,
        })
    }

    pub(crate) async fn complete(
        &self,
        route: &Route,
        timeout: u64,
        messages: &[Value],
        tools: &[Value],
    ) -> Result<Value> {
        let mut body = json!({"model":route.model, "messages":messages, "max_tokens":route.max_tokens, "stream":false, "num_retries":0, "fallbacks":[], "max_fallbacks":0});
        if let Some(effort) = &route.reasoning_effort {
            body["reasoning_effort"] = json!(effort);
        }
        if !tools.is_empty() {
            body["tools"] = json!(tools);
        }
        let result = self
            .exchange(&body, route.request_timeout_seconds.unwrap_or(timeout))
            .await?;
        validate_choice(&result)
    }

    /// The caller obtains the subject exclusively from the authenticated account store.
    pub async fn billed_chat(
        &self,
        route: &Route,
        timeout: u64,
        subject: &str,
        messages: &[Value],
        tool: Option<&Value>,
    ) -> Result<Value> {
        self.billed_tools(
            route,
            timeout,
            subject,
            messages,
            tool.map(std::slice::from_ref).unwrap_or(&[]),
        )
        .await
    }
    pub async fn billed_tools(
        &self,
        route: &Route,
        timeout: u64,
        subject: &str,
        messages: &[Value],
        tools: &[Value],
    ) -> Result<Value> {
        self.billed(route, timeout, subject, messages, tools, None)
            .await
    }
    pub async fn billed_json(
        &self,
        route: &Route,
        timeout: u64,
        subject: &str,
        messages: &[Value],
        schema: Option<Value>,
    ) -> Result<Value> {
        let format = schema.map_or_else(
            || json!({"type":"json_object"}),
            |s| json!({"type":"json_schema","json_schema":{"name":"analysis","schema":s}}),
        );
        self.billed(route, timeout, subject, messages, &[], Some(format))
            .await
    }
    async fn billed(
        &self,
        route: &Route,
        timeout: u64,
        subject: &str,
        messages: &[Value],
        tools: &[Value],
        format: Option<Value>,
    ) -> Result<Value> {
        ensure!(
            !subject.is_empty() && subject.trim() == subject && subject.chars().count() <= 255,
            "invalid billing subject"
        );
        let mut body = json!({"model":route.model,"messages":messages,"max_completion_tokens":route.max_tokens,
            "stream":false,"num_retries":0,"fallbacks":[],"max_fallbacks":0,"user":subject,
            "metadata":{"spend_logs_metadata":{"ai_usage_source":"company_agent"}}});
        if let Some(format) = format {
            body["response_format"] = format;
        }
        if !tools.is_empty() {
            body["tool_choice"] = json!("required");
            body["tools"] = json!(tools);
        }
        if let Some(effort) = &route.reasoning_effort {
            body["reasoning_effort"] = json!(effort);
        }
        let result = self
            .exchange(&body, route.request_timeout_seconds.unwrap_or(timeout))
            .await?;
        validate_choice(&result)?;
        Ok(result)
    }

    /// Send one request to the operator-configured endpoint, using its credential and redirect policy.
    pub async fn request(
        &self,
        body: &Value,
        timeout: Duration,
    ) -> reqwest::Result<reqwest::Response> {
        self.client
            .post(self.endpoint.clone())
            .bearer_auth(&self.key)
            .timeout(timeout)
            .json(body)
            .send()
            .await
    }

    async fn exchange(&self, body: &Value, timeout: u64) -> Result<Value> {
        let mut response = self
            .request(body, Duration::from_secs(timeout))
            .await
            .context("model request failed")?;
        if !response.status().is_success() {
            return Err(GatewayStatus(response.status()).into());
        }
        let mut bytes = vec![];
        while let Some(chunk) = response
            .chunk()
            .await
            .context("model response interrupted")?
        {
            ensure!(
                bytes.len() + chunk.len() <= 4 * 1024 * 1024,
                "model response exceeds size limit"
            );
            bytes.extend_from_slice(&chunk);
        }
        let result: Value =
            serde_json::from_slice(&bytes).context("invalid model response JSON")?;
        Ok(result)
    }
}

fn validate_choice(result: &Value) -> Result<Value> {
    let choice = &result["choices"][0];
    ensure!(
        choice["message"]["role"] == "assistant",
        "missing assistant message"
    );
    let message = &choice["message"];
    let has_calls = message.get("tool_calls").is_some_and(|calls| {
        !calls.is_null() && calls.as_array().is_none_or(|list| !list.is_empty())
    });
    match (choice["finish_reason"].as_str(), has_calls) {
        (Some("tool_calls"), true) | (Some("stop"), false) => Ok(message.clone()),
        _ => Err(anyhow!(
            "model stopped without a complete answer or valid tool-call turn"
        )),
    }
}
