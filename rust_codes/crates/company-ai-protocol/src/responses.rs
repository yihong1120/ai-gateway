use crate::{ProtocolError, allows_store, local_image, object, truthy, validate_choice};
use serde_json::{Value, json};

const FIELDS: &[&str] = &[
    "model",
    "input",
    "instructions",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "stream",
    "max_output_tokens",
    "reasoning",
    "text",
    "temperature",
    "top_p",
    "include",
    "truncation",
];

fn local_tool(tool: &Value, nested: bool) -> Result<(), ProtocolError> {
    if !tool.is_object() {
        return Err(ProtocolError::InvalidTools);
    }
    match tool["type"].as_str() {
        Some("function" | "custom") => Ok(()),
        Some("namespace") if !nested => {
            let tools = tool["tools"].as_array().ok_or(ProtocolError::HostedTools)?;
            tools.iter().try_for_each(|tool| local_tool(tool, true))
        }
        _ => Err(ProtocolError::HostedTools),
    }
}

fn validate_parts(parts: &Value) -> Result<(), ProtocolError> {
    if let Value::Array(parts) = parts {
        for part in parts {
            match part["type"].as_str() {
                Some("input_text" | "output_text") => {}
                Some("input_image") if local_image(&part["image_url"]) => {}
                Some("input_image") => return Err(ProtocolError::RemoteContent),
                _ => return Err(ProtocolError::InvalidInput),
            }
        }
    }
    Ok(())
}

fn validate_item(item: &Value) -> Result<(), ProtocolError> {
    let fields = item.as_object().ok_or(ProtocolError::InvalidInput)?;
    let kind = fields.get("type").map_or(Some("message"), Value::as_str);
    match kind {
        Some("message") if !item["content"].is_string() && !item["content"].is_array() => {
            return Err(ProtocolError::InvalidInput);
        }
        Some(
            "message"
            | "function_call"
            | "function_call_output"
            | "custom_tool_call"
            | "custom_tool_call_output"
            | "reasoning"
            | "compaction",
        ) => {}
        _ => return Err(ProtocolError::StatelessRequired),
    }
    validate_parts(&item["content"])?;
    if matches!(
        kind,
        Some("function_call_output" | "custom_tool_call_output")
    ) {
        validate_parts(&item["output"])?;
    }
    Ok(())
}

pub fn responses_envelope(value: Value) -> Result<Value, ProtocolError> {
    let mut body = object(value)?;
    if ["previous_response_id", "conversation", "background"]
        .iter()
        .any(|key| truthy(body.get(*key)))
        || !allows_store(body.get("store"))
    {
        return Err(ProtocolError::StatelessRequired);
    }
    if let Some(tools) = body.get("tools") {
        for tool in tools.as_array().ok_or(ProtocolError::InvalidTools)? {
            local_tool(tool, false)?;
        }
    }
    if let Some(choice) = body.get("tool_choice") {
        if choice.is_object() {
            if choice["type"] == "allowed_tools" {
                let tools = choice["tools"]
                    .as_array()
                    .ok_or(ProtocolError::InvalidTools)?;
                tools.iter().try_for_each(|tool| local_tool(tool, false))?;
            } else {
                local_tool(choice, false)?;
            }
        } else {
            validate_choice(choice)?;
        }
    }
    match body.get("input") {
        Some(Value::String(_)) => {}
        Some(Value::Array(items)) => items.iter().try_for_each(validate_item)?,
        _ => return Err(ProtocolError::InvalidInput),
    }
    body.retain(|key, _| FIELDS.contains(&key.as_str()));
    if body.get("max_output_tokens").is_none_or(Value::is_null) {
        body.insert("max_output_tokens".into(), json!(8192));
    }
    body.insert("store".into(), Value::Bool(false));
    Ok(Value::Object(body))
}
