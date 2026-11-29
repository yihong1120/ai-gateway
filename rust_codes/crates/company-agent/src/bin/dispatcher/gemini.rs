//! LiteLLM's Gemini schema and signed tool-call history wire contract.
use serde_json::{json, Value};

pub(super) fn route(model: &str) -> bool {
    model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase()
        .starts_with("gemini-")
}

pub(super) fn schema(node: &mut Value) {
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    if let Some(bound) = obj.remove("maxItems") {
        let original = obj
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        obj.insert(
            "description".into(),
            json!(format!("{original} Server-enforced limits: maxItems={bound}.").trim()),
        );
    }
    for key in ["properties", "$defs", "definitions"] {
        if let Some(fields) = obj.get_mut(key).and_then(Value::as_object_mut) {
            for entry in fields.values_mut() {
                schema(entry);
            }
        }
    }
    for key in ["items", "additionalProperties"] {
        if let Some(item) = obj.get_mut(key) {
            schema(item)
        }
    }
    for key in ["anyOf", "oneOf", "allOf", "prefixItems"] {
        if let Some(variants) = obj.get_mut(key).and_then(Value::as_array_mut) {
            for variant in variants {
                schema(variant);
            }
        }
    }
}

/// Graph receipts use canonical job-local IDs; only the projection back to the provider includes this suffix.
pub(super) fn suffix(id: &str) -> Option<&str> {
    let (base, signature) = id.split_once("__thought__")?;
    if id.chars().count() > 128
        && (base.is_empty()
            || base.chars().count() > 128
            || id.chars().count() > 32768
            || signature.is_empty()
            || !signature.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-')
            }))
    {
        return None;
    }
    Some(&id[base.len()..])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_schema_only_traverses_typed_nodes() {
        let mut s = json!({"properties":{"maxItems":{"type":"array","maxItems":4}},"additionalProperties":false});
        schema(&mut s);
        assert_eq!(
            s["properties"]["maxItems"]["description"],
            "Server-enforced limits: maxItems=4."
        );
        assert_eq!(s["additionalProperties"], false);
        assert!(suffix("ordinary").is_none());
        assert_eq!(suffix("p__thought__abc+"), Some("__thought__abc+"));
        assert!(suffix(&format!("p__thought__{}:", "a".repeat(160))).is_none());
    }
}
