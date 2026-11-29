//! Read-only document and DSM operations shared by the Agent worker and MCP authority.
pub mod document;
pub mod nas;
pub mod pdf;
use serde_json::{json, Value};

#[derive(Debug)]
pub enum Error {
    Authentication,
    Domain(String, String),
    Unavailable,
    Denied(&'static str, &'static str),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Authentication => f.write_str("需要有效授權。"),
            Self::Domain(_, s) => f.write_str(s),
            Self::Unavailable => write!(f, "讀取服務暫時無法使用。"),
            Self::Denied(_, s) => f.write_str(s),
        }
    }
}
impl std::error::Error for Error {}
pub fn json_text(value: &Value) -> String {
    match value {
        Value::Object(obj) => {
            let mut keys: Vec<_> = obj.keys().collect();
            keys.sort();
            format!(
                "{{{}}}",
                keys.into_iter()
                    .map(|k| format!("{}: {}", json_text(&json!(k)), json_text(&obj[k])))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        Value::Array(arr) => format!(
            "[{}]",
            arr.iter().map(json_text).collect::<Vec<_>>().join(", ")
        ),
        v => v.to_string(),
    }
}

pub mod eip;
pub fn ascii_json(raw: &str) -> String {
    let mut ascii = String::new();
    for c in raw.chars() {
        if c.is_ascii() && c != '\u{7f}' {
            ascii.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0u16; 2]) {
                ascii.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    ascii
}
pub fn canonical(v: &Value) -> String {
    ascii_json(&json_text(v))
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}
