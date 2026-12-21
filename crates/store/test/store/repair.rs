use super::*;

#[test]
fn repairs_interrupted_trailing_tool_round_idempotently() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");
    let calls = r#"[{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{}"}},{"id":"c2","type":"function","function":{"name":"grep","arguments":"{}"}}]"#;
    store
        .append_message(
            &session.id,
            1,
            &NewMessage::assistant(None, Some(calls), None),
        )
        .unwrap();
    store
        .append_message(
            &session.id,
            2,
            &NewMessage::tool("c1", "read_file", "[tool result: read_file]\nok", false),
        )
        .unwrap();

    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.messages.len(), 4);
    let synthetic = loaded.messages.last().unwrap();
    assert_eq!(synthetic.role, "tool");
    assert_eq!(synthetic.tool_call_id.as_deref(), Some("c2"));
    assert_eq!(synthetic.tool_name.as_deref(), Some("grep"));
    assert!(synthetic.is_error);
    assert!(
        synthetic
            .content
            .as_deref()
            .unwrap()
            .contains("interrupted")
    );

    let loaded_again = store.load_session(&session.id).unwrap();
    assert_eq!(loaded_again.messages.len(), 4);
}

/// Reading a row must not answer a round that is still running.
///
/// `spawn` reads its orchestrator's row from inside that orchestrator's own turn.
/// Repairing the transcript there invents a result for each call in flight, at the
/// exact `seq`s the turn is about to write, so the real results collide on
/// `UNIQUE (session_id, seq)` and the turn aborts.
#[test]
fn a_row_read_does_not_repair_a_live_tool_round() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");
    let calls = r#"[{"id":"c1","type":"function","function":{"name":"spawn","arguments":"{}"}}]"#;
    store
        .append_message(
            &session.id,
            1,
            &NewMessage::assistant(None, Some(calls), None),
        )
        .unwrap();

    let row = store.load_session_row(&session.id).unwrap();
    assert_eq!(row.provider, "test");
    assert_eq!(row.model, "model-a");

    // The live turn still owns seq 2: its own result must be writable.
    store
        .append_message(
            &session.id,
            2,
            &NewMessage::tool("c1", "spawn", "[tool result: spawn]\nqueued", false),
        )
        .unwrap();

    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.messages.len(), 3);
    assert!(loaded.messages.iter().all(|message| !message.is_error));
}
