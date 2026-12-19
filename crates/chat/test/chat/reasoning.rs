use super::{Recorded, SessionOptions};
use crate::dialect::{dialect_plan, gemini, openai};
use chat_protocol::{EffortSupport, ThinkingEffort};
use serde_json::{Value, json};

const LOCAL: &str = "http://localhost/v1";

fn plan(model: &str, level: &str) -> Value {
    let mut options = SessionOptions::default();
    options.set_effort(level).unwrap();
    dialect_plan(gemini::wire(), model, LOCAL, &[], &options, &[], None, "")
        .unwrap()
        .body()
        .clone()
}

#[test]
fn gemini_25_maps_effort_to_a_soft_token_budget() {
    for (level, budget) in [("low", 1024), ("medium", 8192), ("high", 16384)] {
        let body = plan("gemini-2.5-pro", level);
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            budget
        );
        assert!(
            body["generationConfig"]["thinkingConfig"]
                .get("thinkingLevel")
                .is_none()
        );
    }
}

#[test]
fn gemini_3_uses_the_discrete_level_instead_of_the_deprecated_budget() {
    for (level, wire) in [
        ("minimal", "MINIMAL"),
        ("low", "LOW"),
        ("medium", "MEDIUM"),
        ("high", "HIGH"),
        ("xhigh", "XHIGH"),
        ("max", "XHIGH"),
    ] {
        let body = plan("gemini-3.1-pro-preview", level);
        let config = &body["generationConfig"]["thinkingConfig"];
        assert_eq!(config["thinkingLevel"], wire, "{level}");
        assert!(config.get("thinkingBudget").is_none(), "{level}");
    }
}

#[test]
fn gemini_uses_the_documented_default_level_and_skips_thinking_when_off() {
    let mut options = SessionOptions::default();
    let body = dialect_plan(
        gemini::wire(),
        "gemini-3.1-pro-preview",
        LOCAL,
        &[],
        &options,
        &[],
        None,
        "",
    )
    .unwrap()
    .body()
    .clone();
    // No level chosen means the provider's own default: the field is omitted
    // rather than filled with a level the user never asked for.
    let config = &body["generationConfig"]["thinkingConfig"];
    assert!(config.get("thinkingLevel").is_none());
    assert_eq!(config["includeThoughts"], true);
    options.set_effort("off").unwrap();
    let body = dialect_plan(
        gemini::wire(),
        "gemini-3.1-pro-preview",
        LOCAL,
        &[],
        &options,
        &[],
        None,
        "",
    )
    .unwrap()
    .body()
    .clone();
    assert!(body.get("generationConfig").is_none());
}

#[test]
fn gemini_generation_checks_the_model_generation() {
    assert!(!gemini::uses_thinking_level("gemini-2.5-flash"));
    assert!(gemini::uses_thinking_level("gemini-3.1-pro-preview"));
    assert!(gemini::uses_thinking_level("models/gemini-4-carbon"));
}

const NEMOTRON: &str = "nvidia/nemotron-3.5-super-vl-120b-a12b";

fn openai_plan(url: &str, model: &str, level: &str) -> Value {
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
        let body = openai_plan("https://integrate.api.nvidia.com/v1", NEMOTRON, level);
        let support = openai::effort_support(LOCAL, "Qwen/Qwen3-32B", None);
        assert!(support.is_switch_only());
        assert_eq!(
            support.note(ThinkingEffort::High).as_deref(),
            Some("effort control unavailable; thinking is on/off only")
        );
        let unsupported = openai::effort_support("https://api.openai.com/v1", "gpt-4o", None);
        assert!(!unsupported.is_switch_only());
        assert_eq!(
            unsupported.note(ThinkingEffort::High).as_deref(),
            Some("reasoning effort is unsupported by this model")
        );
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
            let body = openai_plan(LOCAL, model, level);
            assert_eq!(body["chat_template_kwargs"], json!({(key): enabled}));
        }
    }
    assert!(
        openai_plan(LOCAL, "Qwen/Qwen3-32B", "low")
            .get("reasoning_effort")
            .is_none()
    );
}

#[test]
fn deepseek_gets_the_effort_it_documents_and_rounds_to_the_nearest() {
    const DEEPSEEK: &str = "deepseek-ai/DeepSeek-V3.1";
    for (level, sent) in [
        ("minimal", "low"),
        ("low", "low"),
        // A tie between low and high goes down: an under-ask is the cheaper
        // mistake on a metered endpoint.
        ("medium", "low"),
        ("high", "high"),
        ("xhigh", "high"),
        ("max", "max"),
    ] {
        let body = openai_plan(LOCAL, DEEPSEEK, level);
        assert_eq!(body["chat_template_kwargs"], json!({"thinking": true}));
        assert_eq!(body["reasoning_effort"], sent, "for {level}");
    }
    let off = openai_plan(LOCAL, DEEPSEEK, "off");
    assert_eq!(off["chat_template_kwargs"], json!({"thinking": false}));
    assert!(off.get("reasoning_effort").is_none());
}

#[test]
fn native_controls_are_endpoint_and_model_specific() {
    const NATIVE: &str = "https://api.openai.com/v1";
    for (level, expected) in [
        ("off", Some("none")),
        ("default", None),
        ("high", Some("high")),
    ] {
        let body = openai_plan(NATIVE, "gpt-5.2", level);
        assert_eq!(
            body.get("reasoning_effort"),
            expected.map(Value::from).as_ref()
        );
        assert!(body.get("chat_template_kwargs").is_none());
    }
    let newer = openai_plan(NATIVE, "gpt-6.3-astra", "xhigh");
    assert_eq!(newer["reasoning_effort"], "xhigh");
    assert!(newer.get("chat_template_kwargs").is_none());
    let body = openai_plan(NATIVE, "gpt-4o", "low");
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
        let body = openai_plan(LOCAL, model, "low");
        assert_eq!(body["chat_template_kwargs"], json!({"thinking": true}));
        assert_eq!(body["reasoning_effort"], "low");
        let off = openai_plan(LOCAL, model, "off");
        assert_eq!(off["chat_template_kwargs"], json!({"thinking": false}));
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
