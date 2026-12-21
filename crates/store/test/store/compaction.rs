use super::*;

#[test]
fn compaction_hides_summarized_messages_on_load() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");
    store
        .append_message(&session.id, 1, &NewMessage::user("old question"))
        .unwrap();
    store
        .append_message(
            &session.id,
            2,
            &NewMessage::assistant(Some("old answer"), None, None),
        )
        .unwrap();
    store
        .append_message(&session.id, 3, &NewMessage::user("new question"))
        .unwrap();

    store
        .save_compaction(&session.id, "the user asked an old question", 2)
        .unwrap();

    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(
        loaded.session.context_summary,
        "the user asked an old question"
    );
    assert_eq!(loaded.session.compacted_until, 2);
    assert_eq!(
        loaded
            .messages
            .iter()
            .map(|message| message.role.as_str())
            .collect::<Vec<_>>(),
        vec!["system", "user"]
    );
    assert_eq!(loaded.messages[1].content.as_deref(), Some("new question"));
}

#[test]
fn compacted_messages_returns_the_rows_the_summary_replaced() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");

    // A system row at seq 0 must never be returned by this reader.
    store
        .append_message(&session.id, 1, &NewMessage::user("old question"))
        .unwrap();
    store
        .append_message(
            &session.id,
            2,
            &NewMessage::assistant(Some("old answer"), None, None),
        )
        .unwrap();
    store
        .append_message(&session.id, 3, &NewMessage::user("middle question"))
        .unwrap();
    store
        .append_message(
            &session.id,
            4,
            &NewMessage::assistant(Some("middle answer"), None, None),
        )
        .unwrap();
    store
        .append_message(&session.id, 5, &NewMessage::user("new question"))
        .unwrap();

    store
        .save_compaction(&session.id, "the old and middle turns", 4)
        .unwrap();

    let folded = store
        .compacted_messages(&session.id)
        .unwrap()
        .into_iter()
        .map(|message| {
            (
                message.seq,
                message.role,
                message.content.unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        folded,
        vec![
            (1, "user".to_string(), "old question".to_string()),
            (2, "assistant".to_string(), "old answer".to_string()),
            (3, "user".to_string(), "middle question".to_string()),
            (4, "assistant".to_string(), "middle answer".to_string()),
        ],
        "compacted_messages must return exactly the non-system rows at or below the boundary, oldest first"
    );

    // A session that was never compacted folds nothing.
    let fresh = new_session(&mut store, "model-b");
    assert!(store.compacted_messages(&fresh.id).unwrap().is_empty());
    // ... and it has no summary or boundary either.
    assert_eq!(
        store.compaction_state(&fresh.id).unwrap(),
        Some((String::new(), -1)),
        "a fresh session has an empty summary and a -1 boundary"
    );
}

/// `/compact` saves through `save_compaction`, which takes the id rather than a
/// `&mut Session`; the TUI therefore has to read the state back out of the row
/// instead of trusting its in-memory `Session`. This pins that read.
#[test]
fn compaction_state_reports_the_summary_and_boundary_from_the_row() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");
    assert_eq!(
        store.compaction_state(&session.id).unwrap(),
        Some((String::new(), -1))
    );

    store
        .append_message(&session.id, 1, &NewMessage::user("question"))
        .unwrap();
    store
        .save_compaction(&session.id, "folded question", 1)
        .unwrap();

    assert_eq!(
        store.compaction_state(&session.id).unwrap(),
        Some(("folded question".to_string(), 1)),
        "the summary and boundary must be visible without reloading the whole session"
    );

    // A rewind past the boundary drops the summary, so the state must follow.
    store.rewind_session(&session.id, 1).unwrap();
    assert_eq!(
        store.compaction_state(&session.id).unwrap(),
        Some((String::new(), -1)),
        "rewinding past the boundary clears the summary"
    );

    // An unknown session is `None`, not an error.
    assert_eq!(store.compaction_state("nope").unwrap(), None);
}
