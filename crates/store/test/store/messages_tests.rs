use super::*;

#[test]
fn round_trips_messages_in_order() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");
    assert_eq!(session.system_prompt, "You are a test.");
    assert_eq!(session.title, "");

    store
        .append_message(
            &session.id,
            1,
            &NewMessage::user("Fix the parser\nmore detail"),
        )
        .unwrap();
    store
        .append_message(
            &session.id,
            2,
            &NewMessage::assistant(
                Some("Checking the file."),
                Some(ASSISTANT_CALLS),
                Some("internal reasoning"),
            ),
        )
        .unwrap();
    store
        .append_message(
            &session.id,
            3,
            &NewMessage::tool(
                "c1",
                "read_file",
                "[tool result: read_file]\nfn main() {}",
                false,
            ),
        )
        .unwrap();

    store
        .update_options(&session.id, r#"{"thinking":true}"#)
        .unwrap();

    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.session.title, "Fix the parser");
    assert_eq!(loaded.session.options_json, r#"{"thinking":true}"#);
    assert_eq!(loaded.messages.len(), 4);
    assert_eq!(
        loaded
            .messages
            .iter()
            .map(|m| m.role.as_str())
            .collect::<Vec<_>>(),
        vec!["system", "user", "assistant", "tool"]
    );
    assert_eq!(
        loaded.messages[2].tool_calls_json.as_deref(),
        Some(ASSISTANT_CALLS)
    );
    assert_eq!(
        loaded.messages[2].reasoning_content.as_deref(),
        Some("internal reasoning")
    );
    assert_eq!(loaded.messages[3].tool_call_id.as_deref(), Some("c1"));
    assert_eq!(loaded.messages[3].tool_name.as_deref(), Some("read_file"));
    assert!(!loaded.messages[3].is_error);
    assert_eq!(
        loaded.messages[3].content.as_deref(),
        Some("[tool result: read_file]\nfn main() {}")
    );
}
