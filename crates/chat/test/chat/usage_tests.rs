//! Tests for the provider's `usage` object as it arrives over the wire.
//!
//! The turn loop records what these produce, and the fixture driver
//! (`fake-model/run_cost.py`) proves the recording end to end; this pins the two
//! decoding shapes, which is where a silent failure would cost a whole bill.

use chat_protocol::TokenUsage;

#[test]
fn a_chat_completions_body_with_usage_decodes_the_two_counts() {
    let body = r#"{
        "choices": [{"message": {"role": "assistant", "content": "hi"}}],
        "usage": {"prompt_tokens": 120, "completion_tokens": 7, "total_tokens": 127}
    }"#;
    let parsed: crate::dialect::openai::ChatResponse = serde_json::from_str(body).unwrap();
    let usage = parsed.usage.map(|usage| usage.to_usage()).expect("usage");
    assert_eq!(usage.input, 120);
    assert_eq!(usage.output, 7);
    // Summed from the parts, never read from `total_tokens`: providers disagree
    // about whether the total counts reasoning tokens.
    assert_eq!(usage.total(), 127);
}

#[test]
fn a_body_with_no_usage_reports_none_rather_than_zero() {
    // "unknown" and "free" are different answers to `/cost`, so an absent object
    // must not decode into a zero.
    let body = r#"{"choices": [{"message": {"role": "assistant", "content": "hi"}}]}"#;
    let parsed: crate::dialect::openai::ChatResponse = serde_json::from_str(body).unwrap();
    assert_eq!(parsed.usage.map(|usage| usage.to_usage()), None);
}

#[test]
fn a_usage_object_that_omits_one_field_still_decodes() {
    // Some gateways send only `prompt_tokens` on a cached hit.
    let body = r#"{
        "choices": [{"message": {"role": "assistant", "content": "hi"}}],
        "usage": {"prompt_tokens": 5}
    }"#;
    let parsed: crate::dialect::openai::ChatResponse = serde_json::from_str(body).unwrap();
    let usage = parsed.usage.map(|usage| usage.to_usage()).expect("usage");
    assert_eq!(usage, TokenUsage::new(5, 0));
    assert!(usage.is_reported(), "a partial count is still a real count");
}

#[test]
fn a_zero_usage_object_is_not_reported() {
    let body = r#"{
        "choices": [{"message": {"role": "assistant", "content": "hi"}}],
        "usage": {"prompt_tokens": 0, "completion_tokens": 0}
    }"#;
    let parsed: crate::dialect::openai::ChatResponse = serde_json::from_str(body).unwrap();
    let usage = parsed.usage.map(|usage| usage.to_usage()).expect("decoded");
    assert!(!usage.is_reported(), "zeroes are not a reported cost");
}

#[test]
fn the_responses_api_spells_the_counts_differently() {
    // The Responses API uses `input_tokens`/`output_tokens`, so a reader that
    // reused the chat shape's field names would find nothing.
    let body = r#"{
        "output": [{"type": "message", "content": [{"type": "output_text", "text": "ok"}]}],
        "usage": {"input_tokens": 4096, "output_tokens": 128, "total_tokens": 4224}
    }"#;
    let usage = crate::dialect::responses::decode(body)
        .expect("usage")
        .1
        .expect("usage");
    assert_eq!(usage, TokenUsage::new(4096, 128));
}

#[test]
fn a_responses_body_without_usage_reports_none() {
    let body =
        r#"{"output": [{"type": "message", "content": [{"type": "output_text", "text": "ok"}]}]}"#;
    assert_eq!(crate::dialect::responses::decode(body).unwrap().1, None);
}
