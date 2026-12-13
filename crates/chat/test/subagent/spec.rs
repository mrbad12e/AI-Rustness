use super::*;

#[test]
fn effort_inherits_unless_overridden() {
    let mut parent = chat_protocol::SessionOptions::default();
    parent.set_effort("high").unwrap();
    let child = |args| SubagentRequest::parse(&args).unwrap().child_options(&parent).unwrap();
    assert_eq!(child(json!({"task":"t"})).effort, parent.effort);
    assert_eq!(child(json!({"task":"t","effort":"default"})).effort, None);
    assert!(!child(json!({"task":"t","effort":"off"})).thinking);
    assert_eq!(child(json!({"task":"t","effort":"low"})).effort, Some(chat_protocol::ThinkingEffort::Low));
    for value in [json!(42), json!("unknown")] {
        assert!(SubagentRequest::parse(&json!({"task":"t","effort":value})).is_err());
    }
}

#[test]
fn a_task_is_required_and_blank_fields_are_ignored() {
    let parsed = SubagentRequest::parse(&json!({"task": "  survey the crate  "})).unwrap();
    assert_eq!(parsed.task, "survey the crate");
    assert_eq!(parsed.agent, "");
    assert_eq!(parsed.scope, SubagentScope::All);
    assert_eq!(parsed.model, None);
    assert_eq!(parsed.provider, None);

    // A delegation with no prompt would start a session that knows only its own
    // instructions, so it is an error the model can read and fix.
    let error = SubagentRequest::parse(&json!({"agent": "explorer"})).unwrap_err();
    assert!(format!("{error:#}").contains("'task' is required"));

    // An empty string is the same as an absent field, not a name to look up.
    let parsed = SubagentRequest::parse(&json!({
        "task": "t",
        "agent": "  ",
        "model": "",
        "provider": "",
    }))
    .unwrap();
    assert_eq!(parsed.agent, "");
    assert_eq!(parsed.model, None);
    assert_eq!(parsed.provider, None);
}


#[test]
fn general_is_spelled_no_persona() {
    // The tool description says to omit `agent` or use `general`; treating that
    // literally would fail with "no agent called general".
    for spelling in ["general", "General", " general "] {
        let parsed = SubagentRequest::parse(&json!({"task": "t", "agent": spelling})).unwrap();
        assert_eq!(parsed.agent, "", "{spelling}");
    }
    let parsed = SubagentRequest::parse(&json!({"task": "t", "agent": "explorer"})).unwrap();
    assert_eq!(parsed.agent, "explorer");
}


#[test]
fn the_scope_is_parsed_and_a_typo_is_a_correctable_error() {
    let web = SubagentRequest::parse(&json!({"task": "t", "scope": "web"})).unwrap();
    assert_eq!(web.scope, SubagentScope::Web);
    let repo = SubagentRequest::parse(&json!({"task": "t", "scope": "repo"})).unwrap();
    assert_eq!(repo.scope, SubagentScope::Repo);
    // Omitted means `all`, the historical behaviour.
    let omitted = SubagentRequest::parse(&json!({"task": "t"})).unwrap();
    assert_eq!(omitted.scope, SubagentScope::All);

    let error = SubagentRequest::parse(&json!({"task": "t", "scope": "workspace"})).unwrap_err();
    assert!(
        format!("{error:#}").contains("'scope' must be one of all, repo, web"),
        "{error:#}"
    );
}

// ------------------------------------------------------------ the step count


