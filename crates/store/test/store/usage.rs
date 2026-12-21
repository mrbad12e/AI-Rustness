//! Unit tests for `store::usage`.

use super::*;

/// Creates a session to attach usage rows to.
fn new_session(store: &mut Store) -> Session {
    store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-a",
            cwd: "/tmp",
            system_prompt: "You are a test.",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..NewSession::default()
        })
        .unwrap()
}

#[test]
fn recorded_usage_is_summed_per_session_and_by_kind() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store);
    let other = new_session(&mut store);

    store
        .record_usage(&session.id, RequestKind::Chat, "model-a", 100, 20)
        .unwrap();
    store
        .record_usage(&session.id, RequestKind::Chat, "model-a", 200, 40)
        .unwrap();
    // A compaction is input-heavy and has no message row of its own, which is why
    // the breakdown has to exist at all.
    store
        .record_usage(&session.id, RequestKind::Compact, "model-a", 5_000, 300)
        .unwrap();
    store
        .record_usage(&other.id, RequestKind::Chat, "model-a", 999, 999)
        .unwrap();

    let report = store.usage_report(Some(&session.id)).unwrap();
    assert_eq!(report.requests, 3);
    assert_eq!(report.input, 5_300);
    assert_eq!(report.output, 360);
    assert_eq!(report.total(), 5_660);

    // One entry per kind, with that kind's own counts, sorted by first appearance
    // in the event log (chat before compact, since it was recorded first).
    assert_eq!(report.by_kind.len(), 2);
    assert_eq!(report.by_kind[0], (RequestKind::Chat, 2, 300, 60));
    assert_eq!(report.by_kind[1], (RequestKind::Compact, 1, 5_000, 300));

    // The database-wide report includes the other session.
    let all = store.usage_report(None).unwrap();
    assert_eq!(all.requests, 4);
    assert_eq!(all.input, 6_299);
}

#[test]
fn a_swarm_request_is_its_own_kind_and_round_trips_through_the_stored_spelling() {
    // The swarm's own review question (§15 q10) is whether orchestrator and worker
    // requests are counted once. They are: one row per request, and `swarm` is a
    // distinct kind rather than "other", so the breakdown in `/cost` shows it.
    assert_eq!(RequestKind::Swarm.as_str(), "swarm");
    assert_eq!(RequestKind::from_str("swarm"), RequestKind::Swarm);
    // The schema keeps the vocabulary in code precisely so a new kind needs no
    // migration; an older or newer binary reading the row must not fail.
    assert_eq!(RequestKind::from_str("orchestrator"), RequestKind::Other);

    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store);
    store
        .record_usage(&session.id, RequestKind::Swarm, "planner", 800, 400)
        .unwrap();
    let report = store.usage_report(Some(&session.id)).unwrap();
    assert_eq!(report.by_kind, vec![(RequestKind::Swarm, 1, 800, 400)]);
}

#[test]
fn a_session_with_no_usage_reports_nothing_rather_than_zero_requests() {
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store);
    let report = store.usage_report(Some(&session.id)).unwrap();
    assert_eq!(report.requests, 0);
    assert!(report.by_kind.is_empty());
    assert!(report.models.is_empty());
}

#[test]
fn models_are_listed_once_and_in_first_seen_order() {
    // A mixed-model session (a sub-agent on a cheaper model) has to bill per model,
    // so the report has to say which models appear.
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store);
    store
        .record_usage(&session.id, RequestKind::Chat, "model-a", 10, 1)
        .unwrap();
    store
        .record_usage(&session.id, RequestKind::Chat, "model-b", 20, 2)
        .unwrap();
    store
        .record_usage(&session.id, RequestKind::Chat, "model-a", 30, 3)
        .unwrap();

    let report = store.usage_report(Some(&session.id)).unwrap();
    assert_eq!(
        report.models,
        vec!["model-a".to_string(), "model-b".to_string()]
    );
}

#[test]
fn an_unknown_stored_kind_reads_back_as_other_rather_than_failing() {
    // Forward compatibility: a database written by a newer binary must not break an
    // older one's cost report.
    assert_eq!(RequestKind::from_str("schedule"), RequestKind::Schedule);
    assert_eq!(RequestKind::from_str("invented-later"), RequestKind::Other);
    // Every kind round-trips through its stored spelling.
    for kind in [
        RequestKind::Chat,
        RequestKind::Compact,
        RequestKind::Dream,
        RequestKind::Memorize,
        RequestKind::Schedule,
        RequestKind::Other,
    ] {
        assert_eq!(RequestKind::from_str(kind.as_str()), kind);
    }
}

#[test]
fn deleting_a_session_removes_its_usage() {
    // Unlike a child's transcript, a bill for a conversation nobody kept is noise.
    let mut store = Store::open_in_memory().unwrap();
    let session = new_session(&mut store);
    store
        .record_usage(&session.id, RequestKind::Chat, "model-a", 10, 1)
        .unwrap();
    assert_eq!(store.usage_report(None).unwrap().requests, 1);

    store.delete_session(&session.id).unwrap();
    assert_eq!(store.usage_report(None).unwrap().requests, 0);
}
