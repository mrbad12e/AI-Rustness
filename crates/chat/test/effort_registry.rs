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

#[test]
fn missing_metadata_has_no_named_efforts_and_clears_saved_effort() {
    let options = chat_protocol::SessionOptions {
        thinking: true,
        effort: Some(chat_protocol::ThinkingEffort::High),
        ..chat_protocol::SessionOptions::default()
    };
    assert!(super::supported_efforts("missing", "model").is_empty());
    let resolved = super::request_options("missing", "model", &options);
    assert_eq!(resolved.effort, None);
}

#[test]
fn metadata_resolves_to_the_nearest_declared_level() {
    let file: super::File =
        serde_json::from_str(r#"{"provider":{"models":{"model":{"efforts":["low","high"]}}}}"#)
            .unwrap();
    let entry = file.model_efforts("provider", "model").unwrap();
    assert_eq!(
        super::resolve(Some(&entry), chat_protocol::ThinkingEffort::Medium),
        Some(chat_protocol::ThinkingEffort::Low)
    );
}
