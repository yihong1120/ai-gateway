//! Request envelopes used by the company AI access routes. Successful upstream
//! responses, including SSE, are forwarded byte-for-byte by the transport.
mod chat;
mod messages;
mod responses;

pub use chat::{chat_attribution_header, chat_envelope};
pub use messages::messages_envelope;
pub use responses::responses_envelope;

use serde_json::{Map, Value};
use std::fmt::{Display, Formatter};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    InvalidInput,
    InvalidTools,
    HostedTools,
    RemoteContent,
    StatelessRequired,
}

impl ProtocolError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput => "ai_access_invalid_input",
            Self::InvalidTools => "ai_access_invalid_tools",
            Self::HostedTools => "ai_access_hosted_tools_not_allowed",
            Self::RemoteContent => "ai_access_remote_content_not_allowed",
            Self::StatelessRequired => "ai_access_stateless_responses_required",
        }
    }

    pub fn status(&self) -> u16 {
        400
    }
}

impl Display for ProtocolError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for ProtocolError {}

fn object(value: Value) -> Result<Map<String, Value>, ProtocolError> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(ProtocolError::InvalidInput),
    }
}

// Python's protocol envelopes accept JSON false and numeric zero for store.
fn allows_store(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => true,
        Some(Value::Number(n)) => n.as_f64() == Some(0.0),
        _ => false,
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

fn validate_choice(value: &Value) -> Result<(), ProtocolError> {
    if value.is_null() || matches!(value.as_str(), Some("auto" | "none" | "required")) {
        Ok(())
    } else {
        Err(ProtocolError::InvalidTools)
    }
}

fn local_image(url: &Value) -> bool {
    url.as_str().is_some_and(|s| {
        [
            "data:image/png;base64,",
            "data:image/jpeg;base64,",
            "data:image/webp;base64,",
        ]
        .iter()
        .any(|prefix| s.starts_with(prefix))
    })
}
