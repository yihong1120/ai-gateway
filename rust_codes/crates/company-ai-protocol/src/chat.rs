use crate::{ProtocolError, allows_store, local_image, object, truthy, validate_choice};
use serde_json::Value;

const REQUEST_FIELDS: &[&str] = &[
    "model",
    "messages",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "stream",
    "stream_options",
    "response_format",
    "max_tokens",
    "max_completion_tokens",
    "temperature",
    "top_p",
    "stop",
    "reasoning_effort",
    "frequency_penalty",
    "presence_penalty",
    "seed",
];

const MESSAGE_FIELDS: &[&str] = &[
    "role",
    "name",
    "content",
    "tool_call_id",
    "tool_calls",
    "reasoning_content",
    "refusal",
    "provider_specific_fields",
];

fn is_function(value: &Value) -> bool {
    value["type"] == "function" && value["function"].is_object()
}

fn filter_part(part: &mut Value) -> Result<(), ProtocolError> {
    let fields = part.as_object_mut().ok_or(ProtocolError::InvalidInput)?;
    match fields.get("type").and_then(Value::as_str) {
        Some("text") if fields.get("text").is_some_and(Value::is_string) => {
            fields.retain(|k, _| matches!(k.as_str(), "text" | "type"));
        }
        Some("image_url") => {
            let image = fields
                .get_mut("image_url")
                .and_then(Value::as_object_mut)
                .ok_or(ProtocolError::RemoteContent)?;
            if !image.get("url").is_some_and(local_image) {
                return Err(ProtocolError::RemoteContent);
            }
            image.retain(|k, _| matches!(k.as_str(), "url" | "detail"));
            fields.retain(|k, _| matches!(k.as_str(), "type" | "image_url"));
        }
        _ => return Err(ProtocolError::InvalidInput),
    }
    Ok(())
}

fn filter_message(value: &mut Value) -> Result<(), ProtocolError> {
    let message = value.as_object_mut().ok_or(ProtocolError::InvalidInput)?;
    let role = message.get("role").and_then(Value::as_str);
    if !matches!(
        role,
        Some("system" | "developer" | "user" | "assistant" | "tool")
    ) {
        return Err(ProtocolError::InvalidInput);
    }
    let assistant = role == Some("assistant");
    message.retain(|k, _| MESSAGE_FIELDS.contains(&k.as_str()));
    if let Some(Value::Object(mut metadata)) = message.remove("provider_specific_fields")
        && assistant
        && metadata.contains_key("thought_signatures")
    {
        let signatures = &metadata["thought_signatures"];
        if !signatures
            .as_array()
            .is_some_and(|a| a.iter().all(Value::is_string))
        {
            return Err(ProtocolError::InvalidInput);
        }
        metadata.retain(|k, _| k == "thought_signatures");
        message.insert("provider_specific_fields".into(), Value::Object(metadata));
    }
    let tool_message = assistant && truthy(message.get("tool_calls"));
    match message.get_mut("content") {
        Some(Value::Array(parts)) => {
            for part in parts {
                filter_part(part)?;
            }
        }
        Some(Value::String(_)) => {}
        None | Some(Value::Null) if tool_message => {}
        _ => return Err(ProtocolError::InvalidInput),
    }
    if let Some(calls) = message.get("tool_calls")
        && (!assistant || !calls.as_array().is_some_and(|a| a.iter().all(is_function)))
    {
        return Err(ProtocolError::InvalidTools);
    }
    Ok(())
}

pub fn chat_envelope(value: Value) -> Result<Value, ProtocolError> {
    let mut body = object(value)?;
    if !body
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
    {
        return Err(ProtocolError::InvalidInput);
    }
    if !allows_store(body.get("store")) {
        return Err(ProtocolError::StatelessRequired);
    }
    let tools = body
        .get("tools")
        .map(|v| v.as_array().ok_or(ProtocolError::InvalidTools))
        .transpose()?;
    let choice = body.get("tool_choice");
    if let Some(value) = choice.filter(|value| !value.is_object()) {
        validate_choice(value)?;
    }
    if tools
        .into_iter()
        .flatten()
        .chain(choice.filter(|v| v.is_object()))
        .any(|v| !is_function(v))
    {
        return Err(ProtocolError::HostedTools);
    }
    let messages = body
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .ok_or(ProtocolError::InvalidInput)?;
    for message in messages {
        filter_message(message)?;
    }
    body.retain(|k, _| REQUEST_FIELDS.contains(&k.as_str()));
    Ok(Value::Object(body))
}

/// Only client product headers are eligible for provider attribution.
pub fn chat_attribution_header(name: &str, value: &str) -> bool {
    (name.eq_ignore_ascii_case("user-agent") || name.eq_ignore_ascii_case("x-goog-api-client"))
        && !value.is_empty()
        && value.len() <= 1024
        && value.bytes().all(|b| (0x20..=0x7e).contains(&b))
}
