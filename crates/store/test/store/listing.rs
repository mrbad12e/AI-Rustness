use super::*;

#[test]
fn delete_cascades_and_list_counts_non_system_messages() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store, "model-a");
    store
        .append_message(&session.id, 1, &NewMessage::user("hello"))
        .unwrap();

    let summaries = store.list_sessions(10).unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].message_count, 1);
    assert_eq!(summaries[0].title, "hello");

    assert_eq!(store.delete_session(&session.id).unwrap(), 1);
    assert!(store.list_sessions(10).unwrap().is_empty());
    let remaining: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
        .unwrap();
    assert_eq!(remaining, 0);
}

#[test]
fn root_session_list_excludes_subagent_children() {
    let mut store = Store::open_in_memory().unwrap();
    let parent = new_session(&mut store, "model-a");
    let child = store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-b",
            cwd: "/tmp",
            system_prompt: "you are a sub-agent",
            options_json: "{}",
            parent_id: &parent.id,
            agent: "explorer",
            ..NewSession::default()
        })
        .unwrap();
    // Both are real conversations: a session with only its system prompt is
    // hidden from the listing (see `listing_hides_sessions_with_only_a_system_message`).
    for session in [&parent, &child] {
        store
            .append_message(&session.id, 1, &NewMessage::user("hello"))
            .unwrap();
    }

    // The complete list still has both rows; the picker list has only the
    // session the user started.
    assert_eq!(store.list_sessions(10).unwrap().len(), 2);
    let roots = store.list_root_sessions(10).unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].id, parent.id);

    // A child is still resumable by id: hiding it from the picker must not make
    // the evidence unreachable.
    let loaded = store.load_session(&child.id).unwrap();
    assert_eq!(loaded.session.parent_id, parent.id);
    assert_eq!(loaded.session.agent, "explorer");
}

#[test]
fn listing_hides_sessions_with_only_a_system_message() {
    let mut store = Store::open_in_memory().unwrap();
    let empty = new_session(&mut store, "model-a");
    let used = new_session(&mut store, "model-a");
    store
        .append_message(&used.id, 1, &NewMessage::user("hello"))
        .unwrap();

    // A row created for a provider switch or an aborted start is not a
    // conversation; showing it as "0 msgs" only pushed real sessions down.
    let summaries = store.list_sessions(10).unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].id, used.id);
    assert_eq!(summaries[0].message_count, 1);
    assert!(
        !store
            .list_root_sessions(10)
            .unwrap()
            .iter()
            .any(|summary| summary.id == empty.id)
    );

    // Hidden from the listing, still reachable by id.
    assert!(store.load_session(&empty.id).is_ok());
}

#[test]
fn scoped_root_session_queries_filter_by_directory_children_and_empty_rows() {
    let mut store = Store::open_in_memory().unwrap();
    let here = new_session(&mut store, "model-a");
    store
        .append_message(&here.id, 1, &NewMessage::user("hello"))
        .unwrap();

    // A newer conversation somewhere else must not be "the one I was on".
    let elsewhere = store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-a",
            cwd: "/somewhere/else",
            system_prompt: "You are a test.",
            options_json: "{}",
            ..NewSession::default()
        })
        .unwrap();
    store
        .append_message(&elsewhere.id, 1, &NewMessage::user("elsewhere"))
        .unwrap();

    // An aborted start is not a conversation to continue.
    let _empty = new_session(&mut store, "model-a");

    // A sub-agent child is stored evidence, not a session the user opened.
    let child = store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-a",
            cwd: "/tmp",
            system_prompt: "you are a sub-agent",
            options_json: "{}",
            parent_id: &here.id,
            agent: "explorer",
            ..NewSession::default()
        })
        .unwrap();
    store
        .append_message(&child.id, 1, &NewMessage::user("explore"))
        .unwrap();

    // Ensure the other directory's conversation is newer regardless of clock resolution.
    store
        .conn
        .execute(
            "UPDATE sessions SET updated_at = '2100-01-01T00:00:00Z' WHERE id = ?1",
            [&elsewhere.id],
        )
        .unwrap();
    assert_eq!(store.list_root_sessions(1).unwrap()[0].id, elsewhere.id);

    // Filter before applying the limit, so newer sessions elsewhere cannot crowd
    // out the current directory's sessions. The picker also hides children and
    // sessions with no conversation.
    for (cwd, expected) in [("/tmp", &here.id), ("/somewhere/else", &elsewhere.id)] {
        let sessions = store.list_root_sessions_in(cwd, 1).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(&sessions[0].id, expected);
        assert_eq!(sessions[0].message_count, 1);
    }
    assert_eq!(store.list_root_sessions_in("/tmp", 10).unwrap().len(), 1);
    assert!(
        store
            .list_root_sessions_in("/nowhere", 10)
            .unwrap()
            .is_empty()
    );

    assert_eq!(
        store.latest_root_session_in("/tmp").unwrap().as_deref(),
        Some(here.id.as_str())
    );
    assert_eq!(
        store
            .latest_root_session_in("/somewhere/else")
            .unwrap()
            .as_deref(),
        Some(elsewhere.id.as_str())
    );
    assert_eq!(store.latest_root_session_in("/nowhere").unwrap(), None);
}

#[test]
fn title_is_truncated_on_char_boundaries() {
    let long = "é".repeat(100);
    let title = derive_title(&format!("{}\nignored", long));
    assert_eq!(title.chars().count(), DEFAULT_TITLE_LEN + 1);
    assert!(title.ends_with('…'));
}
