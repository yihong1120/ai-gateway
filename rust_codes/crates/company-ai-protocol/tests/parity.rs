use company_ai_protocol::{
    chat_attribution_header, chat_envelope, messages_envelope, responses_envelope,
};
use serde_json::Value;

#[test]
fn matches_python_envelopes() {
    // Captured by invoking the three examples.company_ai_access.protocols
    // envelope functions on the input in each row, including the HTTP errors.
    for (index, line) in include_str!("python_envelopes.jsonl").lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let input = row["input"].clone();
        let output = match row["protocol"].as_str().unwrap() {
            "chat" => chat_envelope(input),
            "messages" => messages_envelope(input),
            "responses" => responses_envelope(input),
            other => panic!("unknown protocol {other}"),
        };
        match output {
            Ok(value) => assert_eq!(value, row["body"], "fixture {}", index + 1),
            Err(error) => {
                assert_eq!(error.code(), row["error"], "fixture {}", index + 1);
                assert_eq!(error.status(), row["status"].as_u64().unwrap() as u16);
            }
        }
    }
}

#[test]
fn attribution_keeps_only_short_printable_product_headers() {
    assert!(chat_attribution_header("User-Agent", &"X".repeat(1024)));
    assert!(chat_attribution_header("x-goog-api-client", "agy/2.15"));
    for value in ["", "bad\n", "bad\x7f", "測", &"X".repeat(1025)] {
        assert!(!chat_attribution_header("user-agent", value));
    }
    assert!(!chat_attribution_header("authorization", "private"));
}
