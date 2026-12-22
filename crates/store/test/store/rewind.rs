use super::*;

#[test]
fn rewind_truncates_messages_and_recomputes_title() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");
    store
        .append_message(&session.id, 1, &NewMessage::user("first question"))
        .unwrap();
    store
        .append_message(
            &session.id,
            2,
            &NewMessage::assistant(Some("first answer"), None, None),
        )
        .unwrap();
    store
        .append_message(&session.id, 3, &NewMessage::user("second question"))
        .unwrap();
    store
        .append_message(
            &session.id,
            4,
            &NewMessage::assistant(Some("second answer"), None, None),
        )
        .unwrap();

    let points = store.rewind_points(&session.id).unwrap();
    assert_eq!(
        points.iter().map(|point| point.seq).collect::<Vec<_>>(),
        vec![1, 3]
    );
    assert_eq!(points[0].preview, "first question");
    assert!(store.rewind_session(&session.id, 2).is_err());

    store.rewind_session(&session.id, 3).unwrap();
    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.messages.len(), 3);
    assert_eq!(loaded.session.title, "first question");
    assert_eq!(
        loaded.messages.last().unwrap().content.as_deref(),
        Some("first answer")
    );

    // Rewinding the first user turn leaves only the system prompt.
    store.rewind_session(&session.id, 1).unwrap();
    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.messages.len(), 1);
    assert_eq!(loaded.session.title, "");
    assert!(store.rewind_points(&session.id).unwrap().is_empty());
}

#[test]
fn rewind_before_a_compaction_restores_the_full_transcript() {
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
        .save_compaction(&session.id, "the user asked old and middle questions", 4)
        .unwrap();

    // Rewinding to a turn inside the compacted range must drop the summary and
    // make the remaining raw rows visible again.
    store.rewind_session(&session.id, 3).unwrap();
    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.session.context_summary, "");
    assert_eq!(loaded.session.compacted_until, -1);
    assert_eq!(
        loaded
            .messages
            .iter()
            .map(|message| message.role.as_str())
            .collect::<Vec<_>>(),
        vec!["system", "user", "assistant"]
    );
    assert_eq!(loaded.messages[1].content.as_deref(), Some("old question"));
}

#[test]
fn rewind_after_a_compaction_keeps_the_summary() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");
    store
        .append_message(&session.id, 1, &NewMessage::user("one"))
        .unwrap();
    store
        .append_message(
            &session.id,
            2,
            &NewMessage::assistant(Some("one answer"), None, None),
        )
        .unwrap();
    store
        .append_message(&session.id, 3, &NewMessage::user("two"))
        .unwrap();
    store
        .append_message(
            &session.id,
            4,
            &NewMessage::assistant(Some("two answer"), None, None),
        )
        .unwrap();
    store
        .append_message(&session.id, 5, &NewMessage::user("three"))
        .unwrap();
    store
        .append_message(
            &session.id,
            6,
            &NewMessage::assistant(Some("three answer"), None, None),
        )
        .unwrap();
    store
        .save_compaction(&session.id, "summary of the first turn", 2)
        .unwrap();

    // The rewind point is after the compacted boundary, so the summary still
    // covers rows 0..=2 and must survive.
    store.rewind_session(&session.id, 5).unwrap();
    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(loaded.session.context_summary, "summary of the first turn");
    assert_eq!(loaded.session.compacted_until, 2);
    assert_eq!(
        loaded
            .messages
            .iter()
            .map(|message| message.role.as_str())
            .collect::<Vec<_>>(),
        vec!["system", "user", "assistant"]
    );
    assert_eq!(loaded.messages[1].content.as_deref(), Some("two"));
    assert_eq!(
        store
            .rewind_points(&session.id)
            .unwrap()
            .iter()
            .map(|point| point.seq)
            .collect::<Vec<_>>(),
        vec![1, 3]
    );
}
