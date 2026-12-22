use super::*;

#[test]
fn adapters_write_only_their_wire_fields() {
    for (adapter, keys) in [
        (Adapter::Legacy, &[CHAT_TEMPLATE, REASONING_EFFORT][..]),
        (Adapter::Thinking, &[CHAT_TEMPLATE, REASONING_EFFORT][..]),
        (Adapter::OpenAi, &[REASONING_EFFORT][..]),
        (Adapter::EnableThinking, &[CHAT_TEMPLATE][..]),
        (Adapter::Nemotron35, &[CHAT_TEMPLATE][..]),
        (Adapter::Unsupported, &[][..]),
    ] {
        for thinking in [true, false] {
            for effort in std::iter::once(None).chain(ThinkingEffort::ALL.map(Some)) {
                let mut body = json!({});
                adapter.apply(&mut body, Mode::new(thinking, effort));
                for key in body.as_object().unwrap().keys() {
                    assert!(keys.contains(&key.as_str()), "{adapter:?}: {body}");
                }
            }
        }
    }
}

#[test]
fn metadata_resolved_levels_are_not_clamped_again_by_adapter() {
    for level in ThinkingEffort::ALL {
        if level == ThinkingEffort::None {
            continue;
        }
        let mut body = json!({});
        Adapter::Thinking.apply(&mut body, Mode::Effort(level));
        assert_eq!(body[REASONING_EFFORT], json!(level));
    }
}

#[test]
fn transport_selection_and_explicit_override_remain_independent_of_metadata() {
    assert!(matches!(
        Adapter::resolve("https://api.deepseek.com/v1", "anything", None),
        Adapter::Thinking
    ));
    assert!(matches!(
        Adapter::resolve("https://integrate.api.nvidia.com/v1", "anything", None),
        Adapter::Nemotron35
    ));
    assert!(matches!(
        Adapter::resolve("https://api.openai.com/v1", "new-model", None),
        Adapter::OpenAi
    ));
    assert!(matches!(
        Adapter::resolve("https://api.openai.com/v1", "gpt-4o", None),
        Adapter::OpenAi
    ));
    assert!(matches!(
        Adapter::resolve(
            "https://api.openai.com/v1",
            "new-model",
            Some(chat_protocol::ReasoningAdapter::EnableThinking)
        ),
        Adapter::EnableThinking
    ));
}
