//! Unit tests for `store`.

use super::*;
use crate::messages::{derive_title, DEFAULT_TITLE_LEN};
use permissions::{AccessGrant, Rule};
use rusqlite::params;
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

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

fn new_session(store: &mut Store, model: &str) -> Session {
	store
		.create_session(NewSession {
			provider: "test",
			base_url: "http://localhost/v1",
			model,
			cwd: "/tmp",
			system_prompt: "You are a test.",
			options_json: r#"{"thinking":false}"#,
			context_window: 0,
			permissions: &[],
			..NewSession::default()
		})
		.unwrap()
}

const ASSISTANT_CALLS: &str = r#"[{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"x\"}"}}]"#;

#[test]
fn migrations_apply_once_and_survive_reopen() {
	let tmp = TempDir::new("migrate");
	{
		let store = Store::open(tmp.db()).unwrap();
		let version: i64 = store
			.conn
			.pragma_query_value(None, "user_version", |row| row.get(0))
			.unwrap();
		assert_eq!(version, 10);
	}
	{
		let store = Store::open(tmp.db()).unwrap();
		let version: i64 = store
			.conn
			.pragma_query_value(None, "user_version", |row| row.get(0))
			.unwrap();
		assert_eq!(version, 10);
	}
}

#[test]
fn permissions_round_trip_and_load_by_id() {
	let mut store = Store::open_in_memory().unwrap();
	let rules = vec![
		Rule::allow_read("src/**"),
		Rule::deny_write("*.secret"),
		Rule::allow_command("cargo test"),
	];
	let session = store
		.create_session(NewSession {
			provider: "test",
			base_url: "http://localhost/v1",
			model: "model-a",
			cwd: "/tmp",
			system_prompt: "sys",
			options_json: "{}",
			context_window: 0,
			permissions: &rules,
			..NewSession::default()
		})
		.unwrap();
	assert_eq!(session.permissions, rules);

	// `fetch_session` (used by resume, which has no prefix to resolve) must
	// return the stored rules, not silently fall back to an empty list.
	let loaded = store.load_session(&session.id).unwrap();
	assert_eq!(loaded.session.permissions, rules);

	store
		.update_permissions(&session.id, &rules[..1])
		.unwrap();
	let loaded = store.load_session(&session.id).unwrap();
	assert_eq!(loaded.session.permissions, rules[..1].to_vec());

	// Sessions without a policy stay unrestricted (empty).
	let plain = new_session(&mut store, "model-b");
	assert!(plain.permissions.is_empty());
}

#[test]
fn sandbox_grants_round_trip_and_load_empty_by_default() {
	let mut store = Store::open_in_memory().unwrap();
	let session = new_session(&mut store, "model-a");
	assert!(session.sandbox_grants.is_empty());

	let grants = vec![
		AccessGrant::read("/var/tmp/inputs"),
		AccessGrant::write("/var/tmp/outputs"),
	];
	store.update_sandbox_grants(&session.id, &grants).unwrap();

	// A resume goes through `load_session`, so the grant has to be on the row
	// rather than in the process that approved it.
	let loaded = store.load_session(&session.id).unwrap();
	assert_eq!(loaded.session.sandbox_grants, grants);

	store.update_sandbox_grants(&session.id, &[]).unwrap();
	assert!(
		store
			.load_session(&session.id)
			.unwrap()
			.session
			.sandbox_grants
			.is_empty()
	);
}

#[test]
fn round_trips_messages_in_order() {
	let mut store = Store::open_in_memory().unwrap();
	let session = new_session(&mut store, "model-a");
	assert_eq!(session.system_prompt, "You are a test.");
	assert_eq!(session.title, "");

	store
		.append_message(&session.id, 1, &NewMessage::user("Fix the parser\nmore detail"))
		.unwrap();
	store
		.append_message(
			&session.id,
			2,
			&NewMessage::assistant(
				Some("Checking the file."),
				Some(ASSISTANT_CALLS),
				Some("internal reasoning"),
			),
		)
		.unwrap();
	store
		.append_message(
			&session.id,
			3,
			&NewMessage::tool(
				"c1",
				"read_file",
				"[tool result: read_file]\nfn main() {}",
				false,
			),
		)
		.unwrap();

	store.update_options(&session.id, r#"{"thinking":true}"#)
		.unwrap();

	let loaded = store.load_session(&session.id).unwrap();
	assert_eq!(loaded.session.title, "Fix the parser");
	assert_eq!(loaded.session.options_json, r#"{"thinking":true}"#);
	assert_eq!(loaded.messages.len(), 4);
	assert_eq!(
		loaded
			.messages
			.iter()
			.map(|m| m.role.as_str())
			.collect::<Vec<_>>(),
		vec!["system", "user", "assistant", "tool"]
	);
	assert_eq!(
		loaded.messages[2].tool_calls_json.as_deref(),
		Some(ASSISTANT_CALLS)
	);
	assert_eq!(
		loaded.messages[2].reasoning_content.as_deref(),
		Some("internal reasoning")
	);
	assert_eq!(loaded.messages[3].tool_call_id.as_deref(), Some("c1"));
	assert_eq!(loaded.messages[3].tool_name.as_deref(), Some("read_file"));
	assert!(!loaded.messages[3].is_error);
	assert_eq!(
		loaded.messages[3].content.as_deref(),
		Some("[tool result: read_file]\nfn main() {}")
	);
}

#[test]
fn update_system_prompt_updates_session_and_first_message() {
	let mut store = Store::open_in_memory().unwrap();
	let session = new_session(&mut store, "model-a");

	store
		.update_system_prompt(&session.id, "You are a reviewer.")
		.unwrap();

	let loaded = store.load_session(&session.id).unwrap();
	assert_eq!(loaded.session.system_prompt, "You are a reviewer.");
	assert_eq!(loaded.messages[0].role, "system");
	assert_eq!(
		loaded.messages[0].content.as_deref(),
		Some("You are a reviewer.")
	);
	assert!(store.update_system_prompt("missing", "Nope.").is_err());
}

#[test]
fn context_window_round_trips() {
	let mut store = Store::open_in_memory().unwrap();
	let session = store
		.create_session(NewSession {
			provider: "test",
			base_url: "http://localhost/v1",
			model: "model-a",
			cwd: "/tmp",
			system_prompt: "sys",
			options_json: "{}",
			context_window: 200_000,
			permissions: &[],
			..NewSession::default()
		})
		.unwrap();
	assert_eq!(session.context_window, 200_000);

	let loaded = store.load_session(&session.id).unwrap();
	assert_eq!(loaded.session.context_window, 200_000);
}

#[test]
fn rewind_truncates_messages_and_recomputes_title() {
	let mut store = Store::open_in_memory().unwrap();
	let session = new_session(&mut store, "model-a");
	store
		.append_message(&session.id, 1, &NewMessage::user("first question"))
		.unwrap();
	store
		.append_message(&session.id, 2, &NewMessage::assistant(Some("first answer"), None, None))
		.unwrap();
	store
		.append_message(&session.id, 3, &NewMessage::user("second question"))
		.unwrap();
	store
		.append_message(&session.id, 4, &NewMessage::assistant(Some("second answer"), None, None))
		.unwrap();

	let points = store.rewind_points(&session.id).unwrap();
	assert_eq!(points.iter().map(|point| point.seq).collect::<Vec<_>>(), vec![1, 3]);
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
		.append_message(&session.id, 2, &NewMessage::assistant(Some("old answer"), None, None))
		.unwrap();
	store
		.append_message(&session.id, 3, &NewMessage::user("middle question"))
		.unwrap();
	store
		.append_message(&session.id, 4, &NewMessage::assistant(Some("middle answer"), None, None))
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
	assert_eq!(
		loaded.messages[1].content.as_deref(),
		Some("old question")
	);
}

#[test]
fn rewind_after_a_compaction_keeps_the_summary() {
	let mut store = Store::open_in_memory().unwrap();
	let session = new_session(&mut store, "model-a");
	store
		.append_message(&session.id, 1, &NewMessage::user("one"))
		.unwrap();
	store
		.append_message(&session.id, 2, &NewMessage::assistant(Some("one answer"), None, None))
		.unwrap();
	store
		.append_message(&session.id, 3, &NewMessage::user("two"))
		.unwrap();
	store
		.append_message(&session.id, 4, &NewMessage::assistant(Some("two answer"), None, None))
		.unwrap();
	store
		.append_message(&session.id, 5, &NewMessage::user("three"))
		.unwrap();
	store
		.append_message(&session.id, 6, &NewMessage::assistant(Some("three answer"), None, None))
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

#[test]
fn compaction_hides_summarized_messages_on_load() {
	let mut store = Store::open_in_memory().unwrap();
	let session = new_session(&mut store, "model-a");
	store
		.append_message(&session.id, 1, &NewMessage::user("old question"))
		.unwrap();
	store
		.append_message(&session.id, 2, &NewMessage::assistant(Some("old answer"), None, None))
		.unwrap();
	store
		.append_message(&session.id, 3, &NewMessage::user("new question"))
		.unwrap();

	store
		.save_compaction(&session.id, "the user asked an old question", 2)
		.unwrap();

	let loaded = store.load_session(&session.id).unwrap();
	assert_eq!(loaded.session.context_summary, "the user asked an old question");
	assert_eq!(loaded.session.compacted_until, 2);
	assert_eq!(
		loaded
			.messages
			.iter()
			.map(|message| message.role.as_str())
			.collect::<Vec<_>>(),
		vec!["system", "user"]
	);
	assert_eq!(
		loaded.messages[1].content.as_deref(),
		Some("new question")
	);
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
		.append_message(&session.id, 2, &NewMessage::assistant(Some("old answer"), None, None))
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
		.map(|message| (message.seq, message.role, message.content.unwrap_or_default()))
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
	store.save_compaction(&session.id, "folded question", 1).unwrap();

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
	assert!(synthetic.content.as_deref().unwrap().contains("interrupted"));

	let loaded_again = store.load_session(&session.id).unwrap();
	assert_eq!(loaded_again.messages.len(), 4);
}

#[test]
fn latest_and_prefix_resolution() {
	let mut store = Store::open_in_memory().unwrap();
	let first = new_session(&mut store, "model-a");
	std::thread::sleep(std::time::Duration::from_millis(5));
	let second = new_session(&mut store, "model-b");

	assert_eq!(
		store.load_session("latest").unwrap().session.id,
		second.id
	);
	let by_prefix = store.load_session(&first.id[..13]).unwrap();
	assert_eq!(by_prefix.session.id, first.id);
}

#[test]
fn ambiguous_prefix_is_an_error() {
	let mut store = Store::open_in_memory().unwrap();
	for id in [
		"aaaaaaaa-0000-7000-8000-000000000001",
		"aaaaaaaa-0000-7000-8000-000000000002",
	] {
		store
			.conn
			.execute(
				"INSERT INTO sessions (id, provider, base_url, model, cwd, system_prompt)
				 VALUES (?1, 'p', 'http://x', 'm', '/tmp', 'sys')",
				params![id],
			)
			.unwrap();
	}
	let err = store.load_session("aaaaaaaa").unwrap_err().to_string();
	assert!(err.contains("ambiguous"), "unexpected error: {}", err);
}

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
	assert!(!store
		.list_root_sessions(10)
		.unwrap()
		.iter()
		.any(|summary| summary.id == empty.id));

	// Hidden from the listing, still reachable by id.
	assert!(store.load_session(&empty.id).is_ok());
}

#[test]
fn title_is_truncated_on_char_boundaries() {
	let long = "é".repeat(100);
	let title = derive_title(&format!("{}\nignored", long));
	assert_eq!(title.chars().count(), DEFAULT_TITLE_LEN + 1);
	assert!(title.ends_with('…'));
}

#[test]
fn create_session_stores_the_prompt_verbatim_without_the_launch_dir_note() {
	// The launch-directory note is generated per process, never persisted: a
	// stored note would freeze the creation directory into a resumed session that
	// may run somewhere else. `chat::initial_history`/`history_from_session` add it
	// at history-build time.
	let mut store = Store::open_in_memory().unwrap();
	let session = new_session(&mut store, "model-a");
	let loaded = store.load_session(&session.id).unwrap();
	let system = loaded
		.messages
		.iter()
		.find(|message| message.seq == 0)
		.expect("system row at seq 0");
	assert_eq!(system.content.as_deref(), Some("You are a test."));
	assert_eq!(session.cwd, "/tmp");
}

#[test]
fn fts5_is_available_in_the_bundled_sqlite() {
	// Everything below (recall, notes, memory) is FTS5-backed. `rusqlite` is
	// compiled with `bundled`, whose SQLite ships FTS5, but that is a build-flag
	// assumption worth pinning: without it these become vector-DB problems.
	let store = Store::open_in_memory().unwrap();
	store
		.conn
		.execute_batch(
			"CREATE VIRTUAL TABLE probe USING fts5(body);
			 INSERT INTO probe(body) VALUES ('the quick brown fox');",
		)
		.expect("FTS5 must be compiled in");
	let hits: i64 = store
		.conn
		.query_row("SELECT count(*) FROM probe WHERE probe MATCH 'quick'", [], |row| {
			row.get(0)
		})
		.expect("FTS5 MATCH must work");
	assert_eq!(hits, 1);
}

#[test]
fn concurrent_opens_of_a_fresh_database_all_succeed() {
	// Two harness processes (or the knowledge tools opening their own connection
	// per call) can open the same file at the same time. This used to fail two
	// ways: `PRAGMA journal_mode = WAL` raced before `busy_timeout` was set, and
	// both connections could decide to apply the same migration. Either one
	// turned into a startup error under load.
	let tmp = TempDir::new("concurrent-open");
	let path = tmp.db();
	let mut handles = Vec::new();
	for _ in 0..4 {
		let path = path.clone();
		handles.push(std::thread::spawn(move || {
			let store = Store::open(&path).expect("concurrent open must succeed");
			let version: i64 = store
				.conn
				.pragma_query_value(None, "user_version", |row| row.get(0))
				.unwrap();
			assert!(version >= 6, "migrations must be complete, got {version}");
		}));
	}
	for handle in handles {
		handle.join().expect("worker thread panicked");
	}
}
