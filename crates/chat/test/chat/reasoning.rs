use super::{Recorded, SessionOptions};
use crate::dialect::{dialect_plan, openai};
use serde_json::{json, Value};

const LOCAL: &str = "http://localhost/v1";
const NATIVE: &str = "https://api.openai.com/v1";
const NEMOTRON: &str = "nvidia/nemotron-3.5-super-vl-120b-a12b";

fn plan(url: &str, model: &str, level: &str) -> Value {
    let mut options = SessionOptions::default();
    options.set_effort(level).unwrap();
    dialect_plan(openai::wire(), model, url, &[], &options, &[], None, "")
        .unwrap()
        .body()
        .clone()
}

#[test]
fn nemotron_uses_only_native_switches() {
    for (level, expected) in [
        ("off", json!({"enable_thinking":false})),
        ("default", json!({"enable_thinking":true})),
        ("low", json!({"enable_thinking":true,"medium_effort":true})),
        (
            "medium",
            json!({"enable_thinking":true,"medium_effort":true}),
        ),
        (
            "high",
            json!({"enable_thinking":true,"medium_effort":false}),
        ),
    ] {
        let body = plan("https://integrate.api.nvidia.com/v1", NEMOTRON, level);
        assert_eq!(body["chat_template_kwargs"], expected);
        assert!(body.get("reasoning_effort").is_none());
    }
}

#[test]
fn template_switches_do_not_send_unsupported_effort() {
    for (model, key) in [
        ("Qwen/Qwen3-32B", "enable_thinking"),
        ("deepseek-ai/DeepSeek-V3.1", "thinking"),
    ] {
        for (level, enabled) in [("off", false), ("low", true)] {
            let body = plan(LOCAL, model, level);
            assert_eq!(body["chat_template_kwargs"], json!({(key): enabled}));
            assert!(body.get("reasoning_effort").is_none());
        }
    }
}

#[test]
fn native_controls_are_endpoint_and_model_specific() {
    for (level, expected) in [
        ("off", Some("none")),
        ("default", None),
        ("high", Some("high")),
    ] {
        let body = plan(NATIVE, "gpt-5.2", level);
        assert_eq!(
            body.get("reasoning_effort"),
            expected.map(Value::from).as_ref()
        );
        assert!(body.get("chat_template_kwargs").is_none());
    }
    let body = plan(NATIVE, "gpt-4o", "low");
    assert!(body.get("chat_template_kwargs").is_none());
    assert!(body.get("reasoning_effort").is_none());
}

#[test]
fn unknown_models_and_proxies_keep_legacy_request() {
    for model in [
        "unknown",
        "gpt-5.2",
        "Qwen/Qwen3-32B-custom",
        "nvidia/nemotron-3.5-super-vl-120b-a12b-custom",
    ] {
        let body = plan(LOCAL, model, "low");
        assert_eq!(body["chat_template_kwargs"], json!({"thinking":true}));
        assert_eq!(body["reasoning_effort"], "low");
        let off = plan(LOCAL, model, "off");
        assert_eq!(off["chat_template_kwargs"], json!({"thinking":false}));
        assert!(off.get("reasoning_effort").is_none());
    }
}

#[test]
fn reasoning_aliases_match_for_messages_and_deltas() {
    for (mut fields, expected) in [
        (json!({"reasoning":"new"}), "new"),
        (json!({"reasoning_content":"old"}), "old"),
        (json!({"reasoning":"new","reasoning_content":"old"}), "old"),
        (json!({"reasoning":"new","reasoning_content":""}), "new"),
        (json!({"reasoning":{"tokens":1}}), ""),
    ] {
        fields["role"] = json!("assistant");
        fields["content"] = json!("answer");
        let body = json!({"choices":[{"message":fields}]});
        let (message, _) = openai::decode(&body.to_string()).unwrap();
        assert_eq!(
            message.reasoning_content.as_deref().unwrap_or_default(),
            expected
        );
        let mut observer = Recorded::default();
        let mut stream = openai::wire().streamer(true, &mut observer);
        let chunk = json!({"choices":[{"delta":fields}]});
        stream.payload(&chunk.to_string()).unwrap();
        stream.finish();
        assert_eq!(observer.reasoning, expected);
        assert_eq!(observer.content, "answer");
    }
}
