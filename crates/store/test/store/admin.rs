//! The `admin_requests` audit table: it records, it does not grant.
//!
//! A row is written after the outcome is known, and the reader is what `/admin`
//! prints. The point of these tests is that the table cannot be read as an
//! approval: the newest row is the newest *request*, and deleting a session
//! removes its trail with it.

use super::*;

fn store() -> Store {
    Store::open_in_memory().expect("in-memory store")
}

/// Creates a session to attach audit rows to.
fn new_session(store: &mut Store, title: &str) -> Session {
    store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-a",
            cwd: "/tmp",
            system_prompt: title,
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..NewSession::default()
        })
        .unwrap()
}

#[test]
fn a_request_is_recorded_and_read_back_newest_first() {
    let mut store = store();
    let session = new_session(&mut store, "t");
    store
        .record_admin_request(
            &session.id,
            "call-1",
            "install_package",
            "libssl-dev",
            "build needs headers",
            "reviewed",
            "user_reported_completed",
        )
        .expect("record");
    store
        .record_admin_request(
            &session.id,
            "call-2",
            "restart_service",
            "nginx",
            "config changed",
            "denied",
            "denied",
        )
        .expect("record");

    let rows = store.admin_history(10).expect("history");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].target, "nginx", "newest first");
    assert_eq!(rows[0].decision, "denied");
    assert_eq!(rows[1].operation, "install_package");
    assert_eq!(rows[1].outcome, "user_reported_completed");
}

#[test]
fn the_history_can_be_scoped_to_one_session() {
    let mut store = store();
    let first = new_session(&mut store, "a");
    let second = new_session(&mut store, "b");
    for (session, target) in [(&first, "libssl-dev"), (&second, "nginx")] {
        store
            .record_admin_request(
                &session.id,
                "call",
                "install_package",
                target,
                "reason",
                "denied",
                "denied",
            )
            .expect("record");
    }
    let rows = store.admin_history_for(&first.id, 10).expect("history");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].target, "libssl-dev");
}

#[test]
fn deleting_a_session_takes_its_audit_rows_with_it() {
    let mut store = store();
    let session = new_session(&mut store, "t");
    store
        .record_admin_request(
            &session.id,
            "call",
            "restart_service",
            "nginx",
            "why",
            "reviewed",
            "user_reported_failed",
        )
        .expect("record");
    store.delete_session(&session.id).expect("delete");
    assert!(store.admin_history(10).expect("history").is_empty());
}
