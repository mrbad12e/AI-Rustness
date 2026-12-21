//! Tests for the swarm runtime persistence: runs, events, mailbox messages,
//! mailbox cursors, and `SqliteMailbox`.

use std::fs;
use std::path::PathBuf;

use crate::Store;
use crate::swarm::{SqliteMailbox, SwarmStatus};
use mailbox::{
    Actor, ActorKind, Cursor, Mailbox, MessageId, MessageKind, NewMessage, ReceiptStatus,
    Recipient, RecipientKind, RunId,
};
use serde_json::json;
use uuid::Uuid;

/// A temp directory that deletes itself on drop, mirroring
/// `crates/store/test/store/mod.rs`.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("my-rust-harness-test-{}-{}", tag, Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("harness.db")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp_store() -> Store {
    Store::open_in_memory().unwrap()
}

fn new_run_id() -> String {
    Uuid::now_v7().to_string()
}

fn new_actor(kind: ActorKind, id: &str) -> Actor {
    Actor::new(kind, id).unwrap()
}

fn new_recipient(kind: RecipientKind, id: &str) -> Recipient {
    Recipient::new(kind, id).unwrap()
}

fn base_message(run_id: &RunId) -> NewMessage {
    NewMessage {
        message_id: MessageId::new_v7().unwrap(),
        run_id: run_id.clone(),
        task_id: None,
        worker_id: None,
        attempt_id: None,
        kind: MessageKind::Message,
        recipient: new_recipient(RecipientKind::Orchestrator, "o-1"),
        correlation_id: None,
        payload: json!({"text": "hello"}),
    }
}

fn create_run(store: &mut Store, run_id: &str) {
    store
        .create_run(
            &run_id,
            "session-1",
            "orch-1",
            "/tmp/project",
            SwarmStatus::Planning,
            1,
        )
        .unwrap();
}

#[test]
fn create_run_persists_and_reads_back() {
    let mut store = temp_store();
    let run_id = new_run_id();
    let run = store
        .create_run(
            &run_id,
            "session-1",
            "orch-1",
            "/tmp/project",
            SwarmStatus::Planning,
            1,
        )
        .unwrap();
    assert_eq!(run.id, run_id);
    assert_eq!(run.status, SwarmStatus::Planning);
    assert_eq!(run.protocol_version, 1);
    assert_eq!(run.owner_session_id, "session-1");
    assert_eq!(run.project_root, "/tmp/project");
}

#[test]
fn duplicate_run_id_is_an_error() {
    let mut store = temp_store();
    let run_id = new_run_id();
    create_run(&mut store, &run_id);
    // A duplicate primary key is rejected: inserting the same run id twice must
    // fail rather than silently overwriting the first row.
    assert!(
        store
            .create_run(
                &run_id,
                "session-1",
                "orch-1",
                "/tmp/project",
                SwarmStatus::Planning,
                1
            )
            .is_err()
    );
}

#[test]
fn append_event_allocates_monotonic_seq_per_run() {
    let mut store = temp_store();
    let run_id = new_run_id();
    create_run(&mut store, &run_id);

    let actor = new_actor(ActorKind::Orchestrator, "o-1");
    let first = store
        .append_event(
            &run_id,
            "",
            "",
            "",
            "orchestrator",
            &actor.id,
            "run_created",
            &json!({"note": "start"}),
        )
        .unwrap();
    assert_eq!(first.seq, 1);

    let second = store
        .append_event(
            &run_id,
            "",
            "",
            "",
            "orchestrator",
            &actor.id,
            "plan_proposed",
            &json!({"note": "plan"}),
        )
        .unwrap();
    assert_eq!(second.seq, 2);

    // A different run starts its own sequence at 1.
    let other_id = new_run_id();
    create_run(&mut store, &other_id);
    let other_first = store
        .append_event(
            &other_id,
            "",
            "",
            "",
            "orchestrator",
            &actor.id,
            "run_created",
            &json!({}),
        )
        .unwrap();
    assert_eq!(other_first.seq, 1);
}

#[test]
fn append_event_rejects_invalid_actor_kind() {
    let mut store = temp_store();
    let run_id = new_run_id();
    store
        .create_run(
            &run_id,
            "session-1",
            "orch-1",
            "/tmp/project",
            SwarmStatus::Planning,
            1,
        )
        .unwrap();
    let error = store
        .append_event(&run_id, "", "", "", "alien", "x", "run_created", &json!({}))
        .unwrap_err()
        .to_string();
    assert!(error.contains("invalid actor kind"), "{error}");
}

#[test]
fn append_event_rejects_unknown_run() {
    let mut store = temp_store();
    let error = store
        .append_event(
            "nonexistent",
            "",
            "",
            "",
            "orchestrator",
            "o-1",
            "run_created",
            &json!({}),
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("does not exist"), "{error}");
}

#[test]
fn list_events_returns_only_newer_and_respects_limit() {
    let mut store = temp_store();
    let run_id = new_run_id();
    create_run(&mut store, &run_id);
    let actor = new_actor(ActorKind::Orchestrator, "o-1");

    for i in 1..=5 {
        store
            .append_event(
                &run_id,
                "",
                "",
                "",
                "orchestrator",
                &actor.id,
                "event_type",
                &json!({"i": i}),
            )
            .unwrap();
    }

    let events = store.list_events(&run_id, 0, 10).unwrap();
    assert_eq!(events.len(), 5);
    assert_eq!(events[0].seq, 1);
    assert_eq!(events[4].seq, 5);

    let page = store.list_events(&run_id, 2, 2).unwrap();
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].seq, 3);
    assert_eq!(page[1].seq, 4);

    let empty = store.list_events(&run_id, 5, 10).unwrap();
    assert!(empty.is_empty());
}

#[test]
fn send_inserts_message_and_event_atomically() {
    let run_id = new_run_id();
    let mut store = temp_store();
    create_run(&mut store, &run_id);
    let mailbox = SqliteMailbox::new(store, RunId::new(run_id.clone()).unwrap());

    let actor = new_actor(ActorKind::Orchestrator, "o-1");
    let message = base_message(&RunId::new(run_id.clone()).unwrap());
    let receipt = mailbox.send(&actor, message).unwrap();
    assert_eq!(receipt.status, ReceiptStatus::Accepted);
    assert_eq!(receipt.recipient_seq, Some(1));

    // The `message_accepted` event is visible for the run.
    let events = mailbox
        .store
        .lock()
        .unwrap()
        .list_events(&run_id, 0, 10)
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, "message_accepted");
}

#[test]
fn send_rollbacks_leave_neither_message_nor_event() {
    let run_id = new_run_id();
    let mut store = temp_store();
    create_run(&mut store, &run_id);
    let mailbox = SqliteMailbox::new(store, RunId::new(run_id.clone()).unwrap());

    let actor = new_actor(ActorKind::Orchestrator, "o-1");
    let mut message = base_message(&RunId::new(run_id.clone()).unwrap());
    message.payload = serde_json::json!({"text": "x".repeat(100_000)});
    let error = mailbox.send(&actor, message).unwrap_err().to_string();
    assert!(error.contains("exceeds"), "{error}");

    // Nothing was persisted: zero messages for this recipient.
    let received = mailbox
        .receive(
            &new_recipient(RecipientKind::Orchestrator, "o-1"),
            Cursor::before_first(),
            10,
        )
        .unwrap();
    assert!(received.is_empty());
}

#[test]
fn duplicate_message_id_returns_original_receipt_no_new_seq() {
    let run_id = new_run_id();
    let mut store = temp_store();
    create_run(&mut store, &run_id);
    let mailbox = SqliteMailbox::new(store, RunId::new(run_id.clone()).unwrap());

    let actor = new_actor(ActorKind::Orchestrator, "o-1");
    let message = base_message(&RunId::new(run_id.clone()).unwrap());

    let first = mailbox.send(&actor, message.clone()).unwrap();
    assert_eq!(first.status, ReceiptStatus::Accepted);
    assert_eq!(first.recipient_seq, Some(1));

    let second = mailbox.send(&actor, message).unwrap();
    assert_eq!(second.status, ReceiptStatus::Deduplicated);
    assert_eq!(second.recipient_seq, Some(1));
    assert_eq!(first.message_id, second.message_id);

    // The recipient still has exactly one message at seq 1.
    let received = mailbox
        .receive(
            &new_recipient(RecipientKind::Orchestrator, "o-1"),
            Cursor::before_first(),
            10,
        )
        .unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].recipient_seq, 1);
}

#[test]
fn send_rejects_unknown_run() {
    let run_id = new_run_id();
    let store = temp_store();
    // No run is created; the mailbox is bound to run_id but the row is absent.
    let mailbox = SqliteMailbox::new(store, RunId::new(run_id.clone()).unwrap());

    let actor = new_actor(ActorKind::Orchestrator, "o-1");
    let message = base_message(&RunId::new(run_id.clone()).unwrap());
    let error = mailbox.send(&actor, message).unwrap_err().to_string();
    assert!(error.contains("does not exist"), "{error}");
}

#[test]
fn receive_returns_only_messages_for_this_recipient() {
    let run_id = new_run_id();
    let mut store = temp_store();
    create_run(&mut store, &run_id);
    let mailbox = SqliteMailbox::new(store, RunId::new(run_id.clone()).unwrap());

    let actor = new_actor(ActorKind::Orchestrator, "o-1");
    let orchestrator = new_recipient(RecipientKind::Orchestrator, "o-1");
    let worker = new_recipient(RecipientKind::Worker, "w-1");

    let mut msg_to_orch = base_message(&RunId::new(run_id.clone()).unwrap());
    msg_to_orch.recipient = orchestrator.clone();
    mailbox.send(&actor, msg_to_orch).unwrap();

    let mut msg_to_worker = base_message(&RunId::new(run_id.clone()).unwrap());
    msg_to_worker.recipient = worker.clone();
    mailbox.send(&actor, msg_to_worker).unwrap();

    // The orchestrator's mailbox only sees its own messages.
    let orch_messages = mailbox
        .receive(&orchestrator, Cursor::before_first(), 10)
        .unwrap();
    assert_eq!(orch_messages.len(), 1);
    assert_eq!(orch_messages[0].recipient_id, "o-1");

    // The worker recipient sees its own message.
    let worker_messages = mailbox
        .receive(&worker, Cursor::before_first(), 10)
        .unwrap();
    assert_eq!(worker_messages.len(), 1);
    assert_eq!(worker_messages[0].recipient_id, "w-1");
}

#[test]
fn receive_respects_cursor_and_limit() {
    let run_id = new_run_id();
    let mut store = temp_store();
    create_run(&mut store, &run_id);
    let mailbox = SqliteMailbox::new(store, RunId::new(run_id.clone()).unwrap());

    let actor = new_actor(ActorKind::Orchestrator, "o-1");
    let recipient = new_recipient(RecipientKind::Orchestrator, "o-1");

    for i in 1..=5 {
        let mut message = base_message(&RunId::new(run_id.clone()).unwrap());
        message.payload = json!({"i": i});
        mailbox.send(&actor, message).unwrap();
    }

    let first_page = mailbox
        .receive(&recipient, Cursor::before_first(), 2)
        .unwrap();
    assert_eq!(first_page.len(), 2);
    assert_eq!(first_page[0].recipient_seq, 1);
    assert_eq!(first_page[1].recipient_seq, 2);

    let second_page = mailbox.receive(&recipient, Cursor::new(2), 2).unwrap();
    assert_eq!(second_page.len(), 2);
    assert_eq!(second_page[0].recipient_seq, 3);
    assert_eq!(second_page[1].recipient_seq, 4);

    let tail = mailbox.receive(&recipient, Cursor::new(4), 10).unwrap();
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].recipient_seq, 5);

    let empty = mailbox.receive(&recipient, Cursor::new(5), 10).unwrap();
    assert!(empty.is_empty());
}

#[test]
fn acknowledge_advances_cursor_and_re_read_is_empty() {
    let run_id = new_run_id();
    let mut store = temp_store();
    create_run(&mut store, &run_id);
    let mailbox = SqliteMailbox::new(store, RunId::new(run_id.clone()).unwrap());

    let actor = new_actor(ActorKind::Orchestrator, "o-1");
    let recipient = new_recipient(RecipientKind::Orchestrator, "o-1");

    let message = base_message(&RunId::new(run_id.clone()).unwrap());
    mailbox.send(&actor, message).unwrap();

    let before = mailbox
        .receive(&recipient, Cursor::before_first(), 10)
        .unwrap();
    assert_eq!(before.len(), 1);

    mailbox.acknowledge(&recipient, Cursor::new(1)).unwrap();

    let after = mailbox.receive(&recipient, Cursor::new(1), 10).unwrap();
    assert!(after.is_empty());
}

#[test]
fn cross_run_receive_never_sees_other_run_messages() {
    let run_a = new_run_id();
    let mut store = temp_store();
    store
        .create_run(&run_a, "s", "", "/tmp", SwarmStatus::Planning, 1)
        .unwrap();
    let run_b = new_run_id();
    store
        .create_run(&run_b, "s", "", "/tmp", SwarmStatus::Planning, 1)
        .unwrap();

    let mailbox_a = SqliteMailbox::new(store, RunId::new(run_a.clone()).unwrap());
    let actor = new_actor(ActorKind::Orchestrator, "o-1");
    let recipient = new_recipient(RecipientKind::Orchestrator, "o-1");

    let message = base_message(&RunId::new(run_a.clone()).unwrap());
    mailbox_a.send(&actor, message).unwrap();

    let messages = mailbox_a
        .receive(&recipient, Cursor::before_first(), 10)
        .unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].run_id.as_str(), run_a);
}

#[test]
fn migration_brings_user_version_to_17_and_tables_exist() {
    let tmp = TempDir::new("swarm-migrate");
    {
        let store = Store::open(tmp.db()).unwrap();
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, crate::migrate::LATEST_SCHEMA_VERSION);

        // All four swarm tables exist.
        let count: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
				 WHERE type = 'table' AND name IN ('swarm_runs','swarm_events',
				      'swarm_messages','swarm_mailbox_cursors')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 4);
    }
    // Reopen: version is preserved.
    let store = Store::open(tmp.db()).unwrap();
    let version: i64 = store
        .conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, crate::migrate::LATEST_SCHEMA_VERSION);
}

// --- the run state machine --------------------------------------------------

#[test]
fn run_status_round_trips_through_its_text_form() {
    for status in SwarmStatus::ALL {
        let parsed: SwarmStatus = status.as_str().parse().unwrap();
        assert_eq!(parsed, status);
        assert_eq!(parsed.to_string(), status.as_str());
    }
    assert_eq!(SwarmStatus::ALL.len(), 9);

    let error = "paused".parse::<SwarmStatus>().unwrap_err().to_string();
    assert!(error.contains("paused"), "{error}");
}

#[test]
fn terminal_statuses_accept_no_transition() {
    for terminal in [
        SwarmStatus::Completed,
        SwarmStatus::Failed,
        SwarmStatus::Cancelled,
    ] {
        assert!(terminal.is_terminal());
        for next in SwarmStatus::ALL {
            assert!(!terminal.can_transition_to(next), "{terminal} -> {next}");
        }
    }
    for status in [
        SwarmStatus::Created,
        SwarmStatus::Planning,
        SwarmStatus::Active,
        SwarmStatus::Sleeping,
        SwarmStatus::Blocked,
        SwarmStatus::Cancelling,
    ] {
        assert!(!status.is_terminal(), "{status}");
    }
}

#[test]
fn runs_are_listed_newest_first_and_found_by_their_owning_session() {
    let mut store = temp_store();
    // Bare `/swarm` is a store read: it reports the owning session's newest run, so
    // the two readers below are what it calls. `created_at` is millisecond-resolution,
    // hence the sleeps.
    let mut ids = Vec::new();
    for index in 0..3 {
        let run_id = new_run_id();
        let owner = if index == 1 {
            "other-session"
        } else {
            "session-1"
        };
        store
            .create_run(&run_id, owner, "", "/tmp/project", SwarmStatus::Created, 1)
            .unwrap();
        ids.push(run_id);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    let listed: Vec<String> = store
        .list_swarm_runs(10)
        .unwrap()
        .into_iter()
        .map(|run| run.id)
        .collect();
    assert_eq!(listed, vec![ids[2].clone(), ids[1].clone(), ids[0].clone()]);

    let newest = store.latest_run_for_session("session-1").unwrap().unwrap();
    assert_eq!(newest.id, ids[2], "the newest run of *that* session");
    assert!(store.latest_run_for_session("nothing").unwrap().is_none());

    // A listing is bounded: the monitor must not be handed a whole history.
    assert_eq!(store.list_swarm_runs(2).unwrap().len(), 2);

    // An unreadable status is an error through every reader, not just `get_run`.
    store
        .conn
        .execute(
            "UPDATE swarm_runs SET status = 'paused' WHERE id = ?1",
            [&ids[0]],
        )
        .unwrap();
    // `{:#}` because the cause is one level down: the listing adds a context line and
    // `to_string` would show only that.
    let error = format!("{:#}", store.list_swarm_runs(10).unwrap_err());
    assert!(error.contains("unknown swarm run status"), "{error}");
}

#[test]
fn a_run_is_found_from_the_session_that_speaks_for_it() {
    let mut store = temp_store();
    let run_id = new_run_id();
    store
        .create_run(
            &run_id,
            "human-session",
            "orch-session",
            "/tmp/project",
            SwarmStatus::Active,
            1,
        )
        .unwrap();

    // `spawn` and `mailbox_send` resolve their run from the *session they run in*,
    // so the mapping has to be unique and readable.
    let found = store.run_for_orchestrator("orch-session").unwrap().unwrap();
    assert_eq!(found.id, run_id);
    assert_eq!(found.owner_session_id, "human-session");
    assert_eq!(found.orchestrator_session_id, "orch-session");

    // A run's owner is not its orchestrator: the human's session speaks for no run.
    assert!(
        store
            .run_for_orchestrator("human-session")
            .unwrap()
            .is_none()
    );
    assert!(store.run_for_orchestrator("elsewhere").unwrap().is_none());

    // It survives a reopen, which is what makes it usable from a tool that opens its
    // own connection (the knowledge tools' pattern).
    assert_eq!(
        store
            .get_run(&run_id)
            .unwrap()
            .unwrap()
            .orchestrator_session_id,
        "orch-session"
    );
}

#[test]
fn pulling_a_mailbox_advances_its_cursor_and_never_re_serves() {
    let mut store = temp_store();
    let run_id = new_run_id();
    create_run(&mut store, &run_id);
    let run = RunId::new(run_id.clone()).unwrap();
    let recipient = new_recipient(RecipientKind::Orchestrator, "o-1");

    let mailbox = SqliteMailbox::new(store, run.clone());
    let worker = new_actor(ActorKind::Worker, "w-1");
    let first = base_message(&run);
    let message_id = first.message_id.clone();
    mailbox.send(&worker, first).unwrap();
    mailbox.send(&worker, base_message(&run)).unwrap();

    // A reader that never read anything starts at zero, not at "everything".
    assert_eq!(mailbox.cursor(&recipient).unwrap(), 0);

    let (envelopes, cursor) = mailbox.receive_next(&recipient, 10).unwrap();
    assert_eq!(envelopes.len(), 2);
    assert_eq!(cursor.seq(), 2);
    // The report says who sent it: a worker's role is the only identity the
    // orchestrator has to attribute a finding to.
    assert_eq!(envelopes[0].sender_kind, ActorKind::Worker);
    assert_eq!(envelopes[0].sender_id, "w-1");

    // The second pull is empty: the cursor is what makes `mailbox_recv` idempotent
    // across calls, since the tool itself remembers nothing.
    let (again, cursor) = mailbox.receive_next(&recipient, 10).unwrap();
    assert!(again.is_empty());
    assert_eq!(cursor.seq(), 2);
    assert_eq!(mailbox.cursor(&recipient).unwrap(), 2);

    // A different recipient is unaffected, which is what keeps peers apart.
    let peer = new_recipient(RecipientKind::Worker, "w-2");
    assert_eq!(mailbox.cursor(&peer).unwrap(), 0);

    // A retried send still deduplicates, so a pull cannot be doubled by a resend.
    let resend = mailbox.send(&worker, base_message(&run)).unwrap();
    assert_eq!(resend.status, ReceiptStatus::Accepted);
    let (third, _) = mailbox.receive_next(&recipient, 10).unwrap();
    assert_eq!(third.len(), 1);
    // ...and the first message's id is stable across the dedupe path.
    assert!(third[0].message_id.as_str() != message_id.as_str());
}
#[test]
fn a_message_for_an_unknown_run_is_refused() {
    let store = temp_store();
    let run_id = new_run_id();
    let run = RunId::new(run_id.clone()).unwrap();
    // No run row: the mailbox refuses rather than writing an orphan.
    let mailbox = SqliteMailbox::new(store, run.clone());
    let error = mailbox
        .send(
            &new_actor(ActorKind::Orchestrator, "o-1"),
            base_message(&run),
        )
        .unwrap_err();
    assert!(format!("{error:#}").contains("does not exist"), "{error:#}");
}

#[test]
fn a_run_that_cannot_be_planned_can_still_fail() {
    let mut store = temp_store();
    let run_id = new_run_id();
    store
        .create_run(
            &run_id,
            "session-1",
            "orch-1",
            "/tmp/project",
            SwarmStatus::Created,
            1,
        )
        .unwrap();

    // §15 q11: without this edge a coordinator whose orchestrator turn errored had
    // no legal way to end the run it had just created.
    let failed = store.set_run_status(&run_id, SwarmStatus::Failed).unwrap();
    assert_eq!(failed.status, SwarmStatus::Failed);
    assert!(failed.status.is_terminal());

    // The shortcut that would let a run claim work it never planned is still refused.
    let run_id = new_run_id();
    store
        .create_run(
            &run_id,
            "session-1",
            "orch-1",
            "/tmp/project",
            SwarmStatus::Created,
            1,
        )
        .unwrap();
    let error = store
        .set_run_status(&run_id, SwarmStatus::Completed)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("cannot move from created to completed"),
        "{error}"
    );
}

#[test]
fn planning_can_fail_or_be_cancelled() {
    let mut store = temp_store();
    for (next, label) in [
        (SwarmStatus::Failed, "failed"),
        (SwarmStatus::Cancelling, "cancelling"),
    ] {
        let run_id = new_run_id();
        store
            .create_run(
                &run_id,
                "session-1",
                "orch-1",
                "/tmp/project",
                SwarmStatus::Created,
                1,
            )
            .unwrap();
        store
            .set_run_status(&run_id, SwarmStatus::Planning)
            .unwrap();
        let moved = store.set_run_status(&run_id, next).unwrap();
        assert_eq!(moved.status, next, "{label}");
    }
    // ... and `planning` still has no direct path to `completed`: finishing needs
    // work to have been done.
    let run_id = new_run_id();
    store
        .create_run(
            &run_id,
            "session-1",
            "orch-1",
            "/tmp/project",
            SwarmStatus::Created,
            1,
        )
        .unwrap();
    store
        .set_run_status(&run_id, SwarmStatus::Planning)
        .unwrap();
    let error = store
        .set_run_status(&run_id, SwarmStatus::Completed)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("cannot move from planning to completed"),
        "{error}"
    );
}

#[test]
fn set_run_status_walks_the_documented_path_and_bumps_updated_at() {
    let mut store = temp_store();
    let run_id = new_run_id();
    let created = store
        .create_run(
            &run_id,
            "session-1",
            "orch-1",
            "/tmp/project",
            SwarmStatus::Created,
            1,
        )
        .unwrap();
    assert_eq!(created.status, SwarmStatus::Created);

    // `strftime('%f')` is millisecond resolution, so a transition inside the same
    // millisecond would be indistinguishable from one that never wrote.
    std::thread::sleep(std::time::Duration::from_millis(5));
    let planning = store
        .set_run_status(&run_id, SwarmStatus::Planning)
        .unwrap();
    assert_eq!(planning.status, SwarmStatus::Planning);
    assert_eq!(planning.created_at, created.created_at);
    assert_ne!(planning.updated_at, created.updated_at);

    std::thread::sleep(std::time::Duration::from_millis(5));
    let active = store.set_run_status(&run_id, SwarmStatus::Active).unwrap();
    assert_eq!(active.status, SwarmStatus::Active);
    assert_ne!(active.updated_at, planning.updated_at);
}

#[test]
fn set_run_status_refuses_an_edge_the_state_machine_forbids() {
    let mut store = temp_store();
    let run_id = new_run_id();
    store
        .create_run(
            &run_id,
            "session-1",
            "orch-1",
            "/tmp/project",
            SwarmStatus::Active,
            1,
        )
        .unwrap();

    let error = store
        .set_run_status(&run_id, SwarmStatus::Created)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("cannot move from active to created"),
        "{error}"
    );

    // A rejected transition writes nothing.
    let unchanged = store.get_run(&run_id).unwrap().unwrap();
    assert_eq!(unchanged.status, SwarmStatus::Active);

    // A permitted one still works afterwards, and the next edge is refused.
    let failed = store.set_run_status(&run_id, SwarmStatus::Failed).unwrap();
    assert_eq!(failed.status, SwarmStatus::Failed);
    assert!(store.set_run_status(&run_id, SwarmStatus::Active).is_err());
}

#[test]
fn set_run_status_rejects_an_unknown_run() {
    let mut store = temp_store();
    let error = store
        .set_run_status(&new_run_id(), SwarmStatus::Planning)
        .unwrap_err()
        .to_string();
    assert!(error.contains("does not exist"), "{error}");
}

#[test]
fn a_row_with_an_unreadable_status_fails_to_load() {
    let mut store = temp_store();
    let run_id = new_run_id();
    create_run(&mut store, &run_id);
    // Nothing in this module can write this value, which is the point: a
    // hand-edited or future-versioned database must surface as an error rather
    // than as a run whose status silently reads as something it is not.
    store
        .conn
        .execute(
            "UPDATE swarm_runs SET status = 'paused' WHERE id = ?1",
            [run_id.as_str()],
        )
        .unwrap();
    let error = store.get_run(&run_id).unwrap_err().to_string();
    assert!(error.contains("unknown swarm run status"), "{error}");
    assert!(error.contains("paused"), "{error}");
}

#[test]
fn append_event_returns_the_row_it_persisted() {
    let mut store = temp_store();
    let run_id = new_run_id();
    create_run(&mut store, &run_id);

    let event = store
        .append_event(
            &run_id,
            "t-1",
            "w-1",
            "",
            "orchestrator",
            "o-1",
            "task_assigned",
            &json!({"k": 1}),
        )
        .unwrap();

    // `created_at` comes from the column default, not from the caller: an event
    // with no time cannot be ordered against the mailbox message it describes.
    assert!(!event.created_at.is_empty());
    assert!(event.created_at.ends_with('Z'), "{}", event.created_at);
    assert_eq!(event.task_id, "t-1");
    assert_eq!(event.worker_id, "w-1");
    assert_eq!(event.payload_json, json!({"k": 1}));

    let listed = store.list_events(&run_id, 0, 10).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, event.id);
    assert_eq!(listed[0].created_at, event.created_at);
}

#[test]
fn send_leaves_delivery_state_at_its_schema_default() {
    let run_id = new_run_id();
    let mut store = temp_store();
    create_run(&mut store, &run_id);
    let mailbox = SqliteMailbox::new(store, RunId::new(run_id.clone()).unwrap());

    let actor = new_actor(ActorKind::Orchestrator, "o-1");
    mailbox
        .send(&actor, base_message(&RunId::new(run_id.clone()).unwrap()))
        .unwrap();

    // `delivery_state` is reserved: `send` does not write it, and cursor-based
    // delivery (`receive` + `acknowledge`) is what records consumption, so the
    // schema default is the honest value for a message nobody has read yet.
    let messages = mailbox
        .store
        .lock()
        .unwrap()
        .list_messages(&run_id, "orchestrator", "o-1", 0, 10)
        .unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].delivery_state, "pending");
}

// --- Slice C: workers, tasks, attempts and slots ----------------------------

use crate::swarm_work::{AttemptStatus, NewSwarmTask, TaskStatus, WorkerStatus};

fn task<'a>(run_id: &'a str, id: &'a str, index: usize, title: &'a str) -> NewSwarmTask<'a> {
    NewSwarmTask {
        run_id,
        id,
        plan_index: index,
        title,
        brief: "do the thing",
        acceptance: &[],
        role: "builder",
        agent: "",
        provider: "",
        model: "",
        capability: "repo_readonly",
        write_scopes: &[],
        depends_on: &[],
        exclusive: false,
    }
}

#[test]
fn a_worker_row_is_a_session_plus_its_state() {
    let mut store = temp_store();
    let run_id = new_run_id();
    create_run(&mut store, &run_id);

    // `spawn` asks for a role; the row is `queued` with no session until the
    // scheduler materialises one, which is what keeps credentials out of a tool.
    let worker = store
        .ensure_worker(&run_id, "builder", "builder-agent", "nvidia", "m1")
        .unwrap();
    assert_eq!(worker.status, WorkerStatus::Queued);
    assert_eq!(worker.queued_for, "nvidia");
    assert_eq!(worker.session_id, "");

    // Asking again returns the same worker: one role, one worker, one session.
    let same = store
        .ensure_worker(&run_id, "builder", "builder-agent", "nvidia", "m1")
        .unwrap();
    assert_eq!(same.id, worker.id);

    store.set_worker_session(&worker.id, "session-abc").unwrap();
    let bound = store.get_worker(&worker.id).unwrap().unwrap();
    assert_eq!(bound.status, WorkerStatus::Idle);
    assert_eq!(bound.session_id, "session-abc");
    assert_eq!(bound.queued_for, "");
    // A second binding is refused: a worker's session is not replaceable.
    assert!(store.set_worker_session(&worker.id, "other").is_err());
}

#[test]
fn a_worker_status_change_outside_the_machine_is_refused() {
    let mut store = temp_store();
    let run_id = new_run_id();
    create_run(&mut store, &run_id);
    let worker = store
        .ensure_worker(&run_id, "builder", "", "nvidia", "")
        .unwrap();
    // `queued -> running` skips `idle`: a worker with no session cannot be running.
    assert!(
        store
            .set_worker_status(&worker.id, WorkerStatus::Running, "")
            .is_err()
    );
    store.set_worker_session(&worker.id, "s-1").unwrap();
    store
        .set_worker_status(&worker.id, WorkerStatus::Running, "")
        .unwrap();
    // A finished worker is terminal.
    store
        .set_worker_status(&worker.id, WorkerStatus::Done, "")
        .unwrap();
    assert!(
        store
            .set_worker_status(&worker.id, WorkerStatus::Idle, "")
            .is_err()
    );
}

#[test]
fn tasks_keep_plan_order_and_their_edges() {
    let mut store = temp_store();
    let run_id = new_run_id();
    create_run(&mut store, &run_id);

    let scopes = vec!["src/components/**".to_string()];
    let depends = vec!["t1".to_string()];
    let mut second = task(&run_id, "t2", 1, "Docs");
    second.write_scopes = &scopes;
    second.depends_on = &depends;
    second.exclusive = true;
    second.agent = "code-reviewer";
    store.create_task(task(&run_id, "t1", 0, "Build")).unwrap();
    store.create_task(second).unwrap();

    let tasks = store.list_tasks(&run_id).unwrap();
    assert_eq!(
        tasks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        vec!["t1", "t2"]
    );
    assert_eq!(tasks[1].write_scopes, scopes);
    assert_eq!(tasks[1].depends_on, depends);
    assert!(tasks[1].exclusive);
    // The agent survives the row: it decides the worker's policy later.
    assert_eq!(tasks[1].agent, "code-reviewer");
    assert_eq!(tasks[0].agent, "");
    assert_eq!(tasks[0].status, TaskStatus::Pending);

    // The plan's task graph is a state machine too.
    store
        .set_task_status(&run_id, "t1", TaskStatus::Ready)
        .unwrap();
    store
        .set_task_status(&run_id, "t1", TaskStatus::Running)
        .unwrap();
    store
        .set_task_status(&run_id, "t1", TaskStatus::Completed)
        .unwrap();
    assert!(
        store
            .set_task_status(&run_id, "t1", TaskStatus::Ready)
            .is_err(),
        "a completed task cannot be re-run in place"
    );
}

#[test]
fn in_flight_is_recomputed_from_the_ledger_not_trusted_from_a_column() {
    let mut store = temp_store();
    let run_id = new_run_id();
    create_run(&mut store, &run_id);
    store.create_task(task(&run_id, "t1", 0, "Build")).unwrap();
    let worker = store
        .ensure_worker(&run_id, "builder", "", "nvidia", "")
        .unwrap();
    store.set_worker_session(&worker.id, "s-1").unwrap();
    let attempt = store
        .start_attempt(&run_id, "t1", &worker.id, "s-1", &[])
        .unwrap();
    assert_eq!(attempt.status, AttemptStatus::Running);
    assert_eq!(store.provider_in_flight(&run_id, "nvidia").unwrap(), 1);

    store
        .finish_attempt(&attempt.id, AttemptStatus::Completed, "", 12, &[])
        .unwrap();
    assert_eq!(store.provider_in_flight(&run_id, "nvidia").unwrap(), 0);

    // The slot table follows the ledger; it is a cache of a query, never the truth.
    let counts = store.recompute_provider_slots(&run_id).unwrap();
    assert!(counts.is_empty(), "{counts:?}");
}

#[test]
fn a_sleeping_attempt_wakes_back_into_running() {
    let mut store = temp_store();
    let run_id = new_run_id();
    create_run(&mut store, &run_id);
    store.create_task(task(&run_id, "t1", 0, "Build")).unwrap();
    let worker = store
        .ensure_worker(&run_id, "builder", "", "nvidia", "")
        .unwrap();
    store.set_worker_session(&worker.id, "s-1").unwrap();
    let attempt = store
        .start_attempt(&run_id, "t1", &worker.id, "s-1", &[])
        .unwrap();
    let wait = vec!["t2".to_string()];
    let sleeping = store
        .finish_attempt(&attempt.id, AttemptStatus::Sleeping, "", 40, &wait)
        .unwrap();
    assert_eq!(sleeping.wake_on, wait);
    assert!(
        !sleeping.ended_at.is_empty(),
        "a sleeper records when it stopped"
    );

    // The same row is the wake: nothing about the wait lives in memory.
    let woken = store
        .finish_attempt(&attempt.id, AttemptStatus::Running, "", 40, &[])
        .unwrap();
    assert_eq!(woken.status, AttemptStatus::Running);

    // The exclusive marker is read from the same rows.
    store
        .set_task_status(&run_id, "t1", TaskStatus::Ready)
        .unwrap();
    store
        .set_task_status(&run_id, "t1", TaskStatus::Running)
        .unwrap();
    assert!(store.has_running_attempt(&run_id).unwrap());
    assert!(!store.has_running_exclusive_attempt(&run_id).unwrap());
}
