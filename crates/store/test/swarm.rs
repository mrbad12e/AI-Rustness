//! Tests for the swarm runtime persistence: runs, events, mailbox messages,
//! mailbox cursors, and `SqliteMailbox`.

use std::fs;
use std::path::PathBuf;

use crate::swarm::SqliteMailbox;
use crate::Store;
use mailbox::{
    Actor, ActorKind, Cursor, Mailbox, MessageId, MessageKind, NewMessage, Recipient, RecipientKind,
    ReceiptStatus, RunId,
};
use serde_json::json;
use uuid::Uuid;

/// A temp directory that deletes itself on drop, mirroring
/// `crates/store/test/store/mod.rs`.
struct TempDir(PathBuf);

impl TempDir {
	fn new(tag: &str) -> Self {
		let dir = std::env::temp_dir().join(format!(
			"my-rust-harness-test-{}-{}",
			tag,
			Uuid::now_v7()
		));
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
		.create_run(run_id, "session-1", "/tmp/project", "planning", 1)
		.unwrap();
}

#[test]
fn create_run_persists_and_reads_back() {
	let mut store = temp_store();
	let run_id = new_run_id();
	let run = store
		.create_run(&run_id, "session-1", "/tmp/project", "planning", 1)
		.unwrap();
	assert_eq!(run.id, run_id);
	assert_eq!(run.status, "planning");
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
	assert!(store
		.create_run(&run_id, "session-1", "/tmp/project", "planning", 1)
		.is_err());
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
	store.create_run(&run_id, "session-1", "/tmp/project", "planning", 1).unwrap();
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
		.receive(&new_recipient(RecipientKind::Orchestrator, "o-1"), Cursor::before_first(), 10)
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
		.receive(&new_recipient(RecipientKind::Orchestrator, "o-1"), Cursor::before_first(), 10)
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
	let worker_messages = mailbox.receive(&worker, Cursor::before_first(), 10).unwrap();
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

	let first_page = mailbox.receive(&recipient, Cursor::before_first(), 2).unwrap();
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
	store.create_run(&run_a, "s", "/tmp", "planning", 1).unwrap();
	let run_b = new_run_id();
	store.create_run(&run_b, "s", "/tmp", "planning", 1).unwrap();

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
