use crate::Settings;
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub struct Backend {
    http: Client,
    url: Url,
    key: String,
}

#[derive(Debug)]
pub enum Failure {
    Authentication,
    Unavailable,
    Denied { code: String, message: String },
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    owner: String,
    subject: String,
    client: String,
    expires: u64,
    issuer: String,
    resource: String,
}

impl Backend {
    pub(crate) fn port(&self) -> Option<u16> {
        self.url.port_or_known_default()
    }
    pub fn new(url: Url, key: String) -> anyhow::Result<Self> {
        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Self { http, url, key })
    }

    pub async fn request(
        &self,
        action: &str,
        assertion: Option<&str>,
        name: Option<&str>,
        args: &Value,
        output: Option<&Value>,
    ) -> Result<Value, Failure> {
        let body =
            json!({"protocol":1,"action":action,"tool":name,"arguments":args,"output":output});
        let payload = serde_json::to_vec(&body).map_err(|_| Failure::Unavailable)?;
        if payload.len() > 256 * 1024 {
            return Err(Failure::Unavailable);
        }
        let mut request = self
            .http
            .post(self.url.clone())
            .bearer_auth(&self.key)
            .timeout(Duration::from_secs(if action == "health" {
                5
            } else {
                125
            }))
            .header("content-type", "application/json")
            .body(payload);
        if let Some(token) = assertion {
            request = request.header("x-company-mcp-assertion", token);
        }
        let mut res = request.send().await.map_err(|_| Failure::Unavailable)?;
        let status = res.status().as_u16();
        let mut bytes = vec![];
        while let Some(chunk) = res.chunk().await.map_err(|_| Failure::Unavailable)? {
            if bytes.len() + chunk.len() > 256 * 1024 {
                return Err(Failure::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| Failure::Unavailable)?;
        if !value.is_object() {
            return Err(Failure::Unavailable);
        }
        match status {
            200 => Ok(value),
            401 => Err(Failure::Authentication),
            409 => {
                let code = value["code"]
                    .as_str()
                    .filter(|s| {
                        !s.is_empty()
                            && s.len() <= 100
                            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    })
                    .ok_or(Failure::Unavailable)?;
                let message = value["message"]
                    .as_str()
                    .filter(|s| s.chars().count() <= 500)
                    .ok_or(Failure::Unavailable)?;
                Err(Failure::Denied {
                    code: code.into(),
                    message: message.into(),
                })
            }
            _ => Err(Failure::Unavailable),
        }
    }

    pub async fn authorize(&self, settings: &Settings, token: &str) -> Result<Identity, Failure> {
        let raw = self
            .request("authorize", Some(token), None, &json!({}), None)
            .await?;
        let person: Identity = serde_json::from_value(raw).map_err(|_| Failure::Unavailable)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Failure::Unavailable)?
            .as_secs();
        if person.owner.is_empty()
            || person.owner.chars().count() > 255
            || person.subject.is_empty()
            || person.subject.chars().count() > 255
            || person.issuer != settings.issuer
            || person.resource != settings.resource
            || !settings.clients.contains(&person.client)
            || person.expires <= now
            || person.expires - now > 300
        {
            return Err(Failure::Authentication);
        }
        Ok(person)
    }
}
