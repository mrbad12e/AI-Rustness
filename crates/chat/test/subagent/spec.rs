use super::*;

#[test]
fn effort_inherits_unless_overridden() {
    let mut parent = chat_protocol::SessionOptions::default();
    parent.set_effort("high").unwrap();
    let child = |args| {
        SubagentRequest::parse(&args)
            .unwrap()
            .child_options(&parent)
            .unwrap()
    };
    assert_eq!(
        child(json!({"agent":"explorer","task":"t"})).effort,
        parent.effort
    );
    assert_eq!(
        child(json!({"agent":"explorer","task":"t","effort":"default"})).effort,
        None
    );
    assert!(!child(json!({"agent":"explorer","task":"t","effort":"off"})).thinking);
    assert_eq!(
        child(json!({"agent":"explorer","task":"t","effort":"low"})).effort,
        Some(chat_protocol::ThinkingEffort::Low)
    );
    for value in [json!(42), json!("unknown")] {
        assert!(
            SubagentRequest::parse(&json!({"agent":"explorer","task":"t","effort":value})).is_err()
        );
    }
}

/// The child inherits the parent's whole option set, not just its level: a
/// field added to `SessionOptions` must not silently stop at the delegation.
#[test]
fn the_child_inherits_every_parent_option() {
    let mut parent = chat_protocol::SessionOptions::default();
    parent.set_effort("medium").unwrap();
    parent.reasoning_adapter = Some(chat_protocol::ReasoningAdapter::Nemotron);
    parent.stream = false;
    parent.tool_choice = "required".into();
    parent.max_output_tokens = Some(4096);
    let child = SubagentRequest::parse(&json!({"agent":"explorer","task":"t"}))
        .unwrap()
        .child_options(&parent)
        .unwrap();
    assert_eq!(child.effort, parent.effort);
    assert_eq!(child.reasoning_adapter, parent.reasoning_adapter);
    assert_eq!(child.stream, parent.stream);
    assert_eq!(child.tool_choice, parent.tool_choice);
    assert_eq!(child.max_output_tokens, parent.max_output_tokens);
    assert_eq!(child.retry_attempts, parent.retry_attempts);
}

#[test]
fn task_and_agent_are_required() {
    let error = SubagentRequest::parse(&json!({"agent": "explorer"})).unwrap_err();
    assert!(error.to_string().contains("'task' is required"));
    for args in [
        json!({"task":"t"}),
        json!({"task":"t", "agent":"  "}),
        json!({"task":"t", "agent":null}),
        json!({"task":"t", "agent":42}),
    ] {
        let error = SubagentRequest::parse(&args).unwrap_err();
        assert!(error.to_string().contains("'agent' is required"));
    }
}

#[test]
fn every_agent_name_is_passed_to_the_host_for_lookup() {
    for spelling in ["general", "General", " general ", "explorer"] {
        let parsed = SubagentRequest::parse(&json!({
            "task": "  survey the crate  ", "agent": spelling, "model": "", "provider": ""
        }))
        .unwrap();
        assert_eq!(parsed.agent, spelling.trim());
        assert_eq!(parsed.task, "survey the crate");
        assert_eq!(parsed.model, None);
        assert_eq!(parsed.provider, None);
    }
}

#[test]
fn the_scope_is_parsed_and_a_typo_is_a_correctable_error() {
    let web =
        SubagentRequest::parse(&json!({"agent":"explorer","task": "t", "scope": "web"})).unwrap();
    assert_eq!(web.scope, SubagentScope::Web);
    let repo =
        SubagentRequest::parse(&json!({"agent":"explorer","task": "t", "scope": "repo"})).unwrap();
    assert_eq!(repo.scope, SubagentScope::Repo);
    // Omitted means `all`, the historical behaviour.
    let omitted = SubagentRequest::parse(&json!({"agent":"explorer","task": "t"})).unwrap();
    assert_eq!(omitted.scope, SubagentScope::All);

    let error =
        SubagentRequest::parse(&json!({"agent":"explorer","task": "t", "scope": "workspace"}))
            .unwrap_err();
    assert!(
        format!("{error:#}").contains("'scope' must be one of all, repo, web"),
        "{error:#}"
    );
}

// ------------------------------------------------------------ the step count
