//! Unit tests for provider model metadata parsing.

use super::*;

fn parse(json: &str) -> ModelsResponse {
    serde_json::from_str(json).unwrap()
}

fn first_window(json: &str) -> Option<usize> {
    parse(json).data[0].context_window()
}

#[test]
fn reads_common_context_window_fields() {
    for (field, tokens) in [
        ("context_length", 128_000),
        ("context_window", 32_768),
        ("max_context_length", 131_072),
        ("max_model_len", 8_192),
        ("max_input_tokens", 200_000),
    ] {
        let json = format!(r#"{{"data":[{{"id":"m","{}":{}}}]}}"#, field, tokens);
        assert_eq!(first_window(&json), Some(tokens), "field {}", field);
    }
}

#[test]
fn reads_nested_top_provider_context_length() {
    let json = r#"{"data":[{"id":"m","top_provider":{"context_length":65536}}]}"#;
    assert_eq!(first_window(json), Some(65_536));
}

#[test]
fn conflicting_fields_take_the_smallest_window() {
    let json = r#"{"data":[{"id":"m","context_length":128000,"top_provider":{"context_length":8192}}]}"#;
    assert_eq!(first_window(json), Some(8_192));
}

#[test]
fn missing_zero_or_nonsense_metadata_is_none() {
    assert_eq!(first_window(r#"{"data":[{"id":"m"}]}"#), None);
    assert_eq!(
        first_window(r#"{"data":[{"id":"m","context_length":0,"max_model_len":0}]}"#),
        None
    );
    assert_eq!(
        first_window(r#"{"data":[{"id":"m","context_length":"huge"}]}"#),
        None
    );
}

#[test]
fn ignores_unknown_fields() {
    let json = r#"{"data":[{"id":"m","name":"Model","pricing":{"prompt":"0"}}]}"#;
    assert_eq!(first_window(json), None);
}
