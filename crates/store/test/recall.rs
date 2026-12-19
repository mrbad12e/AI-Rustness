//! Tests for transcript recall (FTS5 over `messages`).

use crate::{NewMessage, NewSession, Store};

fn new_session(store: &mut Store) -> String {
    store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-a",
            cwd: "/work/project",
            system_prompt: "You are a test.",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..NewSession::default()
        })
        .unwrap()
        .id
}

fn add(store: &mut Store, session: &str, seq: i64, role: &str, content: &str) {
    store
        .append_message(session, seq, &NewMessage::user(content))
        .expect("append user message");
    let _ = role; // the helper only stores user turns; kept for readability
}

#[test]
fn recall_finds_text_and_reports_session_context() {
    let mut store = Store::open_in_memory().unwrap();
    let first = new_session(&mut store);
    add(
        &mut store,
        &first,
        1,
        "user",
        "the parser overflows on nested lists",
    );
    let second = new_session(&mut store);
    add(
        &mut store,
        &second,
        1,
        "user",
        "unrelated text about schedulers",
    );

    let hits = store.recall("parser nested", 10).unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].session_id, first);
    assert_eq!(hits[0].seq, 1);
    assert!(hits[0].excerpt.contains("parser"), "{:?}", hits[0].excerpt);
}

#[test]
fn recall_indexes_later_messages_through_the_insert_trigger() {
    // The index is maintained by a trigger on `messages`, not by `append_message`,
    // so a message written after the migration backfill is still searchable.
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store);
    assert_eq!(store.message_index_count().unwrap(), 0);
    add(&mut store, &session, 1, "user", "zebra crossing");
    assert_eq!(store.message_index_count().unwrap(), 1);
    assert_eq!(store.recall("zebra", 5).unwrap().len(), 1);
}

#[test]
fn recall_ignores_rewound_messages() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store);
    add(&mut store, &session, 1, "user", "keep this apple");
    add(&mut store, &session, 2, "user", "discard this banana");
    store.rewind_session(&session, 2).unwrap();

    assert_eq!(store.recall("banana", 5).unwrap().len(), 0);
    assert_eq!(store.recall("apple", 5).unwrap().len(), 1);
    assert_eq!(store.message_index_count().unwrap(), 1);
}

#[test]
fn recall_survives_fts_query_syntax_in_code() {
    // FTS5 reads `-`, `:`, `(`, `*` and bare `AND`/`OR`/`NEAR` as operators, so a
    // code search like `fn main()` or `str_replace - path` used to be a syntax
    // error instead of a search. Each term is quoted, making the query literal.
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store);
    add(
        &mut store,
        &session,
        1,
        "user",
        "fn main() calls str_replace - path a*b AND OR NEAR",
    );

    for query in [
        "fn main()",
        "str_replace - path",
        "a*b",
        "AND",
        "OR",
        "NEAR",
    ] {
        assert!(
            !store.recall(query, 5).unwrap().is_empty(),
            "query {query:?} should match"
        );
    }
}

#[test]
fn recall_of_punctuation_only_returns_nothing_instead_of_erroring() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store);
    add(&mut store, &session, 1, "user", "some real content");

    for query in ["", "   ", "---", "()"] {
        assert_eq!(
            store.recall(query, 5).unwrap(),
            Vec::new(),
            "query {query:?}"
        );
    }
}

#[test]
fn recall_excerpts_are_bounded() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store);
    let long = format!("needle {}", "x".repeat(5000));
    add(&mut store, &session, 1, "user", &long);

    let hits = store.recall("needle", 5).unwrap();
    assert_eq!(hits.len(), 1);
    // The whole 5000-char body must not be handed back to the model.
    assert!(
        hits[0].excerpt.chars().count() < 400,
        "{}",
        hits[0].excerpt.len()
    );
    assert!(hits[0].excerpt.ends_with("chars)"), "{}", hits[0].excerpt);
}

#[test]
fn recall_limit_is_clamped() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store);
    for seq in 1..=5 {
        add(&mut store, &session, seq, "user", "shared token");
    }
    assert_eq!(store.recall("shared", 2).unwrap().len(), 2);
    // A zero/oversized limit must not panic or hammer the database.
    assert_eq!(store.recall("shared", 0).unwrap().len(), 1);
}
#[test]
fn recall_skips_system_boilerplate() {
    // Every session's `seq = 0` prompt contains words like "bash" and "tools".
    // Indexing them would bury a real match under one hit per session.
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store);
    add(
        &mut store,
        &session,
        1,
        "user",
        "the bash tool refused to run",
    );

    let hits = store.recall("bash", 10).unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_ne!(hits[0].role, "system");
}
