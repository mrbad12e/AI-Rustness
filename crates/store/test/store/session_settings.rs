use super::*;

#[test]
fn permissions_round_trip_and_load_by_id() {
    let mut store = Store::open_in_memory().unwrap();
    let rules = vec![
        Rule::allow_read("src/**"),
        Rule::deny_write("*.secret"),
        Rule::allow_command("cargo test"),
    ];
    let session = store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-a",
            cwd: "/tmp",
            system_prompt: "sys",
            options_json: "{}",
            context_window: 0,
            permissions: &rules,
            ..NewSession::default()
        })
        .unwrap();
    assert_eq!(session.permissions, rules);

    // `fetch_session` (used by resume, which has no prefix to resolve) must
    // return the stored rules, not silently fall back to an empty list.
    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.session.permissions, rules);

    store.update_permissions(&session.id, &rules[..1]).unwrap();
    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.session.permissions, rules[..1].to_vec());

    // Sessions without a policy stay unrestricted (empty).
    let plain = new_session(&mut store, "model-b");
    assert!(plain.permissions.is_empty());
}

#[test]
fn sandbox_grants_round_trip_and_load_empty_by_default() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");
    assert!(session.sandbox_grants.is_empty());

    let grants = vec![
        AccessGrant::read("/var/tmp/inputs"),
        AccessGrant::write("/var/tmp/outputs"),
    ];
    store.update_sandbox_grants(&session.id, &grants).unwrap();

    // A resume goes through `load_session`, so the grant has to be on the row
    // rather than in the process that approved it.
    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.session.sandbox_grants, grants);

    store.update_sandbox_grants(&session.id, &[]).unwrap();
    assert!(
        store
            .load_session(&session.id)
            .unwrap()
            .session
            .sandbox_grants
            .is_empty()
    );
}

#[test]
fn switching_models_keeps_the_conversation_and_tool_results() {
    let mut store = Store::open_in_memory().unwrap();
    let mut session = new_session(&mut store, "model-a");
    let id = session.id.clone();
    let calls =
        r#"[{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{}"}}]"#;
    store
        .append_message(&id, 1, &NewMessage::user("Inspect the file"))
        .unwrap();
    store
        .append_message(&id, 2, &NewMessage::assistant(None, Some(calls), None))
        .unwrap();
    store
        .append_message(
            &id,
            3,
            &NewMessage::tool("c1", "read_file", "file contents", false),
        )
        .unwrap();

    let original = session.clone();
    store
        .switch_model(
            &mut session,
            &original.provider,
            &original.base_url,
            "model-b",
            &original.dialect,
            Some(8192),
        )
        .unwrap();
    assert_eq!(session.id, id);
    assert_eq!(session.model, "model-b");
    assert_eq!(
        store.load_session(&id).unwrap().session.context_window,
        8192
    );

    store
        .switch_model(
            &mut session,
            "other",
            "https://other.example",
            "model-c",
            "anthropic",
            None,
        )
        .unwrap();
    assert_eq!(session.id, id);
    assert_eq!(session.context_window, 0);
    store
        .append_message(&session.id, 4, &NewMessage::user("continue"))
        .unwrap();
    let loaded = store.load_session(&id).unwrap();
    assert_eq!(loaded.session.dialect, "anthropic");
    assert_eq!(loaded.session.model, "model-c");
    assert_eq!(loaded.session.context_window, 0);
    let messages = loaded.messages;
    assert_eq!(messages[1].content.as_deref(), Some("Inspect the file"));
    assert_eq!(messages[2].tool_calls_json.as_deref(), Some(calls));
    assert_eq!(messages[3].tool_call_id.as_deref(), Some("c1"));
    assert_eq!(messages[3].content.as_deref(), Some("file contents"));
    assert_eq!(messages[4].content.as_deref(), Some("continue"));
}

#[test]
fn update_provider_switches_the_session_endpoint_and_model() {
    let mut store = Store::open_in_memory().unwrap();
    let session = store
        .create_session(NewSession {
            provider: "openai",
            base_url: "https://api.openai.com/v1",
            model: "gpt-4o",
            cwd: "/tmp",
            system_prompt: "sys",
            options_json: "{}",
            context_window: 0,
            ..NewSession::default()
        })
        .unwrap();
    assert_eq!(session.provider, "openai");
    assert_eq!(session.model, "gpt-4o");

    store
        .update_provider(
            &session.id,
            "anthropic",
            "https://api.anthropic.com",
            "claude-3-5-sonnet",
            "anthropic",
            0,
        )
        .unwrap();

    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.session.provider, "anthropic");
    assert_eq!(loaded.session.base_url, "https://api.anthropic.com");
    assert_eq!(loaded.session.model, "claude-3-5-sonnet");
    // The dialect is written with the endpoint: a fallback that switches vendor
    // must switch the protocol too, or a resumed session sends one vendor's body
    // to the other's URL.
    assert_eq!(loaded.session.dialect, "anthropic");
}

/// A session created without a dialect — every caller before dialects existed —
/// speaks the OpenAI shape, and an empty spelling is stored as that rather than as
/// an empty column.
#[test]
fn a_session_without_a_dialect_is_openai() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");
    assert_eq!(session.dialect, "openai");
}

#[test]
fn update_provider_on_a_missing_session_is_an_error() {
    let mut store = Store::open_in_memory().unwrap();
    let result = store.update_provider("nonexistent", "p", "http://x", "m", "openai", 0);
    assert!(result.is_err());
}
