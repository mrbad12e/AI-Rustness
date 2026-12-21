//! Tests for uncurated notes.

use crate::{NewSession, Store};

fn store() -> Store {
    Store::open_in_memory().unwrap()
}

#[test]
fn notes_round_trip_and_search() {
    let store = store();
    let note = store
        .add_note(
            None,
            "gotcha",
            "bwrap makes /tmp private per bash call",
            "crates/tools",
        )
        .unwrap();
    assert_eq!(note.kind, "gotcha");
    assert_eq!(note.subject, "crates/tools");
    assert_eq!(note.hits, 0);
    assert_eq!(store.get_note(&note.id).unwrap(), Some(note));

    let hits = store.search_notes("bwrap private", 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].note.body.contains("bwrap"));
}

#[test]
fn blank_note_body_is_rejected() {
    let store = store();
    let error = store
        .add_note(None, "fact", "   ", "")
        .unwrap_err()
        .to_string();
    assert!(error.contains("must not be empty"), "{error}");
}

#[test]
fn a_note_cannot_be_a_transcript() {
    // Notes are durable facts, not a copy of the conversation. Without a bound, a
    // runaway loop can dump an entire turn into the store.
    let store = store();
    let huge = "x".repeat(5_000);
    let error = store
        .add_note(None, "fact", &huge, "")
        .unwrap_err()
        .to_string();
    assert!(error.contains("limit is 4000"), "{error}");
    assert!(error.contains("not a transcript"), "{error}");
}

#[test]
fn an_empty_kind_defaults_to_fact() {
    let store = store();
    let note = store.add_note(None, "", "something durable", "").unwrap();
    assert_eq!(note.kind, "fact");
}

#[test]
fn superseded_notes_hide_from_search_but_survive_in_the_log() {
    // Promotion is a soft delete so a wrong promotion stays auditable.
    let store = store();
    let note = store
        .add_note(None, "fact", "the port is 8080", "")
        .unwrap();
    store.supersede_note(&note.id, "memory-1").unwrap();

    assert!(store.search_notes("port", 5).unwrap().is_empty());
    assert_eq!(store.count_notes().unwrap(), 0);
    // Still readable directly, and still linked to what replaced it.
    let stored = store.get_note(&note.id).unwrap().unwrap();
    assert_eq!(stored.superseded_by.as_deref(), Some("memory-1"));
}

#[test]
fn superseding_a_missing_note_errors() {
    let store = store();
    let error = store
        .supersede_note("nope", "memory-1")
        .unwrap_err()
        .to_string();
    assert!(error.contains("no note"), "{error}");
}

#[test]
fn note_search_is_literal_for_code_queries() {
    let store = store();
    store
        .add_note(None, "gotcha", "fn main() must return Result", "")
        .unwrap();
    // Terms are ANDed, and operator characters are quoted away, so these are
    // literal multi-term searches rather than FTS5 expressions.
    for query in ["fn main()", "main() - Result", "fn Result"] {
        assert_eq!(
            store.search_notes(query, 5).unwrap().len(),
            1,
            "query {query:?}"
        );
    }
    // Only punctuation: nothing searchable, so an empty result rather than an error.
    assert!(store.search_notes("()", 5).unwrap().is_empty());
}

#[test]
fn hits_are_counted_so_unused_notes_can_be_retired_on_evidence() {
    let store = store();
    let note = store.add_note(None, "fact", "reusable fact", "").unwrap();
    store
        .bump_note_hits(std::slice::from_ref(&note.id))
        .unwrap();
    store
        .bump_note_hits(std::slice::from_ref(&note.id))
        .unwrap();
    assert_eq!(store.get_note(&note.id).unwrap().unwrap().hits, 2);
}

#[test]
fn list_notes_is_newest_first_and_hides_superseded() {
    let store = store();
    let first = store.add_note(None, "fact", "first", "").unwrap();
    let second = store.add_note(None, "fact", "second", "").unwrap();
    store.supersede_note(&first.id, "memory-1").unwrap();

    let listed = store.list_notes(10).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, second.id);
}

#[test]
fn scoped_note_search_keeps_the_run_and_untagged_notes() {
    let store = store();
    let in_run = store
        .add_note(Some("run-a"), "fact", "run a finding", "")
        .unwrap();
    let other_run = store
        .add_note(Some("run-b"), "fact", "run b finding", "")
        .unwrap();
    let untagged = store
        .add_note(None, "fact", "untagged finding", "")
        .unwrap();

    // `None` is the historical, global search.
    assert_eq!(
        store
            .search_notes_scoped("finding", 10, None)
            .unwrap()
            .len(),
        3
    );

    // A run sees its own and untagged notes, never another run's.
    let hits = store
        .search_notes_scoped("finding", 10, Some("run-a"))
        .unwrap();
    let ids: Vec<&str> = hits.iter().map(|hit| hit.note.id.as_str()).collect();
    assert!(ids.contains(&in_run.id.as_str()));
    assert!(ids.contains(&untagged.id.as_str()));
    assert!(!ids.contains(&other_run.id.as_str()));
}

#[test]
fn notes_are_free_of_a_session_to_survive_it() {
    // `session_id` is not a foreign key: deleting the session must not delete the
    // knowledge that came out of it.
    let mut store = store();
    let session = store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-a",
            cwd: "/work/a",
            system_prompt: "You are a test.",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..NewSession::default()
        })
        .unwrap()
        .id;
    let note = store
        .add_note(Some(&session), "fact", "outlives its session", "")
        .unwrap();

    store.delete_session(&session).unwrap();

    let surviving = store.get_note(&note.id).unwrap().expect("note survives");
    assert_eq!(surviving.session_id.as_deref(), Some(session.as_str()));
}

#[test]
fn notes_in_run_returns_newest_first_filtered_by_run_and_hides_superseded() {
    // The digest a sub-agent inherits is built from this query, so two
    // properties matter: it must not leak another run's notes, and it must not
    // resurrect a note that was already corrected.
    let store = store();
    let mine = store
        .add_note(Some("run-a"), "fact", "shared with the run", "src/a.rs")
        .unwrap();
    store
        .add_note(None, "fact", "written outside a turn", "src/b.rs")
        .unwrap();
    store
        .add_note(Some("run-b"), "fact", "another delegation", "src/c.rs")
        .unwrap();
    let superseded = store
        .add_note(Some("run-a"), "fact", "wrong earlier claim", "src/d.rs")
        .unwrap();
    store.supersede_note(&superseded.id, &mine.id).unwrap();

    let hits = store.notes_in_run("run-a", 8).unwrap();
    let subjects: Vec<&str> = hits.iter().map(|h| h.note.subject.as_str()).collect();

    // Untagged notes are included on purpose: `run` scope is a superset of the
    // old unscoped behaviour, so an untagged note is never hidden from a run.
    assert!(subjects.contains(&"src/a.rs"), "{subjects:?}");
    assert!(subjects.contains(&"src/b.rs"), "{subjects:?}");
    // Another run's notes never appear.
    assert!(!subjects.contains(&"src/c.rs"), "{subjects:?}");
    // A superseded note is hidden from the digest but kept for audit.
    assert!(!subjects.contains(&"src/d.rs"), "{subjects:?}");
    assert!(store.get_note(&superseded.id).unwrap().is_some());
}
