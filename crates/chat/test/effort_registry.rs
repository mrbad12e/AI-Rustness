use super::*;

#[test]
fn project_efforts_override_user_and_carry_docs() {
    let global: super::File = serde_json::from_str(
        r#"{"providers":{"openrouter":{"models":{"x":{"efforts":["low","high"],"docs":"global"},"y":{"efforts":["medium"]}}}}}"#,
    )
    .unwrap();
    let project: super::File = serde_json::from_str(
        r#"{"providers":{"openrouter":{"models":{"x":{"efforts":["minimal","xhigh"],"docs":"project"}}}}}"#,
    )
    .unwrap();
    let mut merged = global;
    for (name, provider) in project.providers {
        merged
            .providers
            .entry(name)
            .or_default()
            .models
            .extend(provider.models);
    }
    let x = merged.providers["openrouter"].models["x"].clone();
    assert_eq!(x.docs.as_deref(), Some("project"));
    assert_eq!(x.efforts, ["minimal", "xhigh"]);
    assert!(merged.providers["openrouter"].models.contains_key("y"));
}

#[test]
fn flat_provider_map_matches_api_json_format() {
    let file: super::File = serde_json::from_str(
        r#"{"localhost":{"models":{"model-a":{"efforts":["low","high"]},"model-b":{"efforts":["medium"]}}},"localhost-2":{"models":{"other-model":{"efforts":["minimal","xhigh"]}}}}"#,
    )
    .unwrap();

    assert_eq!(
        file.providers["localhost"].models["model-a"].efforts,
        ["low", "high"]
    );
    assert_eq!(
        file.providers["localhost-2"].models["other-model"].efforts,
        ["minimal", "xhigh"]
    );
}

#[test]
fn configured_efforts_are_parsed_and_canonicalized() {
    let levels = super::parse_efforts(&["xhigh", "low", "high", "low", "bogus"]);
    assert_eq!(
        levels,
        [
            chat_protocol::ThinkingEffort::Low,
            chat_protocol::ThinkingEffort::High,
            chat_protocol::ThinkingEffort::Xhigh,
        ]
    );
}
