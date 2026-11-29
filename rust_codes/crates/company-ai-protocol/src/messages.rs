use crate::{ProtocolError, object};
use serde_json::Value;

const FIELDS: &[&str] = &[
    "model",
    "messages",
    "max_tokens",
    "system",
    "tools",
    "tool_choice",
    "temperature",
    "top_p",
    "top_k",
    "stop_sequences",
    "stream",
    "thinking",
    "output_config",
    "context_management",
    "service_tier",
];

fn strip_cache_breakpoints(blocks: &mut Value) {
    if let Value::Array(blocks) = blocks {
        for block in blocks.iter_mut().filter_map(Value::as_object_mut) {
            block.remove("cache_control");
        }
    }
}

pub fn messages_envelope(value: Value) -> Result<Value, ProtocolError> {
    let mut body = object(value)?;
    body.retain(|k, _| FIELDS.contains(&k.as_str()));
    match body.get("model").and_then(Value::as_str) {
        Some("Kimi-K2.5" | "Kimi-K2.6" | "DeepSeek-V4-Flash" | "DeepSeek-V4-Pro" | "grok-4.6") => {
            body.remove("thinking");
            if let Some(Value::Object(config)) = body.get_mut("output_config") {
                config.remove("effort");
                if config.is_empty() {
                    body.remove("output_config");
                }
            }
        }
        Some("gemini-3.5-flash-lite") => {
            for key in ["system", "tools"] {
                if let Some(blocks) = body.get_mut(key) {
                    strip_cache_breakpoints(blocks);
                }
            }
            if let Some(Value::Array(messages)) = body.get_mut("messages") {
                for blocks in messages.iter_mut().filter_map(|msg| msg.get_mut("content")) {
                    strip_cache_breakpoints(blocks);
                }
            }
        }
        _ => {}
    }
    Ok(Value::Object(body))
}
