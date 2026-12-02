//! SQLite persistence for chat sessions and their transcripts.
//!
//! The transcript mirrors the chat API wire format: one row per message, with the
//! assistant's `tool_calls` kept as raw JSON so it can be replayed unchanged.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use uuid::Uuid;

const MIGRATIONS: &[(i64, &str)] = &[(1, include_str!("migrations/001_init.sql"))];

const DEFAULT_TITLE_LEN: usize = 60;

pub struct Store {
	conn: Connection,
}

#[derive(Debug, Clone)]
pub struct Session {
	pub id: String,
	pub title: String,
	pub provider: String,
	pub base_url: String,
	pub model: String,
	pub cwd: String,
	pub system_prompt: String,
	pub options_json: String,
	pub created_at: String,
	pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct SessionSummary {
	pub id: String,
	pub title: String,
	pub updated_at: String,
	pub model: String,
	pub message_count: i64,
}

#[derive(Debug, Clone)]
pub struct StoredMessage {
	pub seq: i64,
	pub role: String,
	pub content: Option<String>,
	#[allow(dead_code)] // persisted for future display/audit; replay ignores it
	pub reasoning_content: Option<String>,
	pub tool_calls_json: Option<String>,
	pub tool_call_id: Option<String>,
	#[allow(dead_code)] // persisted for future display/audit; replay ignores it
	pub tool_name: Option<String>,
	#[allow(dead_code)] // persisted for future display/audit; replay ignores it
	pub is_error: bool,
}

pub struct NewSession<'a> {
	pub provider: &'a str,
	pub base_url: &'a str,
	pub model: &'a str,
	pub cwd: &'a str,
	pub system_prompt: &'a str,
	pub options_json: &'a str,
}

#[derive(Debug, Clone)]
pub struct NewMessage<'a> {
	pub role: &'a str,
	pub content: Option<&'a str>,
	pub reasoning_content: Option<&'a str>,
	pub tool_calls_json: Option<&'a str>,
	pub tool_call_id: Option<&'a str>,
	pub tool_name: Option<&'a str>,
	pub is_error: bool,
}

impl<'a> NewMessage<'a> {
	pub fn user(content: &'a str) -> Self {
		Self {
			role: "user",
			content: Some(content),
			reasoning_content: None,
			tool_calls_json: None,
			tool_call_id: None,
			tool_name: None,
			is_error: false,
		}
	}

	pub fn assistant(
		content: Option<&'a str>,
		tool_calls_json: Option<&'a str>,
		reasoning_content: Option<&'a str>,
	) -> Self {
		Self {
			role: "assistant",
			content,
			reasoning_content,
			tool_calls_json,
			tool_call_id: None,
			tool_name: None,
			is_error: false,
		}
	}

	pub fn tool(call_id: &'a str, name: &'a str, content: &'a str, is_error: bool) -> Self {
		Self {
			role: "tool",
			content: Some(content),
			reasoning_content: None,
			tool_calls_json: None,
			tool_call_id: Some(call_id),
			tool_name: Some(name),
			is_error,
		}
	}
}

#[derive(Debug)]
pub struct LoadedSession {
	pub session: Session,
	pub messages: Vec<StoredMessage>,
}

impl Store {
	pub fn open(path: impl AsRef<Path>) -> Result<Self> {
		let path = path.as_ref();
		if let Some(parent) = path.parent() {
			if !parent.as_os_str().is_empty() {
				fs::create_dir_all(parent)
					.with_context(|| format!("creating database directory {}", parent.display()))?;
			}
		}

		let conn = Connection::open(path)
			.with_context(|| format!("opening database {}", path.display()))?;
		conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get::<_, String>(0))
			.context("enabling WAL mode")?;
		Self::init(conn)
	}

	#[cfg(test)]
	pub fn open_in_memory() -> Result<Self> {
		Self::init(Connection::open_in_memory()?)
	}

	fn init(mut conn: Connection) -> Result<Self> {
		conn.pragma_update(None, "foreign_keys", "ON")?;
		conn.pragma_update(None, "synchronous", "NORMAL")?;
		conn.pragma_update(None, "busy_timeout", 5000)?;
		migrate(&mut conn)?;
		Ok(Self { conn })
	}

	/// Creates a session and its `seq = 0` system message atomically.
	pub fn create_session(&mut self, new: NewSession<'_>) -> Result<Session> {
		let id = Uuid::now_v7().to_string();
		let tx = self.conn.transaction()?;
		tx.execute(
			"INSERT INTO sessions (id, provider, base_url, model, cwd, system_prompt, options_json)
			 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
			params![
				id,
				new.provider,
				new.base_url,
				new.model,
				new.cwd,
				new.system_prompt,
				new.options_json
			],
		)
		.context("inserting session")?;
		tx.execute(
			"INSERT INTO messages (session_id, seq, role, content) VALUES (?1, 0, 'system', ?2)",
			params![id, new.system_prompt],
		)
		.context("inserting system message")?;
		tx.commit()?;

		self.fetch_session(&id)?
			.ok_or_else(|| anyhow!("session {} disappeared after insert", id))
	}

	/// Appends a message and bumps `sessions.updated_at` in one transaction.
	/// The first user message also becomes the session title.
	pub fn append_message(&mut self, session_id: &str, seq: i64, msg: &NewMessage<'_>) -> Result<()> {
		let tx = self.conn.transaction()?;
		tx.execute(
			"INSERT INTO messages
			 (session_id, seq, role, content, reasoning_content, tool_calls_json,
			  tool_call_id, tool_name, is_error)
			 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
			params![
				session_id,
				seq,
				msg.role,
				msg.content,
				msg.reasoning_content,
				msg.tool_calls_json,
				msg.tool_call_id,
				msg.tool_name,
				msg.is_error as i64
			],
		)
		.with_context(|| format!("appending {} message at seq {}", msg.role, seq))?;

		tx.execute(
			"UPDATE sessions SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
			 WHERE id = ?1",
			params![session_id],
		)?;

		if msg.role == "user" {
			if let Some(content) = msg.content {
				let title = derive_title(content);
				if !title.is_empty() {
					tx.execute(
						"UPDATE sessions SET title = ?1 WHERE id = ?2 AND title = ''",
						params![title, session_id],
					)?;
				}
			}
		}

		tx.commit()?;
		Ok(())
	}

	pub fn load_session(&mut self, target: &str) -> Result<LoadedSession> {
		let id = self.resolve_session_id(target)?;
		let session = self
			.fetch_session(&id)?
			.ok_or_else(|| anyhow!("session {} not found", id))?;
		let mut messages = self.load_messages(&id)?;
		self.repair_interrupted_tool_calls(&id, &mut messages)?;
		Ok(LoadedSession { session, messages })
	}

	pub fn list_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>> {
		let mut stmt = self.conn.prepare(
			"SELECT s.id, s.title, s.updated_at, s.model,
			        COALESCE(SUM(CASE WHEN m.role <> 'system' THEN 1 ELSE 0 END), 0)
			 FROM sessions s
			 LEFT JOIN messages m ON m.session_id = s.id
			 GROUP BY s.id
			 ORDER BY s.updated_at DESC, s.id DESC
			 LIMIT ?1",
		)?;
		let rows = stmt.query_map(params![limit as i64], |row| {
			Ok(SessionSummary {
				id: row.get(0)?,
				title: row.get(1)?,
				updated_at: row.get(2)?,
				model: row.get(3)?,
				message_count: row.get(4)?,
			})
		})?;
		rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
	}

	/// Updates the session's persisted request options (e.g. thinking mode).
	pub fn update_options(&mut self, session_id: &str, options_json: &str) -> Result<()> {
		let changed = self.conn.execute(
			"UPDATE sessions
			 SET options_json = ?1, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
			 WHERE id = ?2",
			params![options_json, session_id],
		)?;
		if changed == 0 {
			bail!("session {} not found", session_id);
		}
		Ok(())
	}

	pub fn rename_session(&mut self, target: &str, title: &str) -> Result<()> {
		let id = self.resolve_session_id(target)?;
		self.conn.execute(
			"UPDATE sessions SET title = ?1, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
			 WHERE id = ?2",
			params![title, id],
		)?;
		Ok(())
	}

	pub fn delete_session(&mut self, target: &str) -> Result<usize> {
		let id = self.resolve_session_id(target)?;
		self.conn
			.execute("DELETE FROM sessions WHERE id = ?1", params![id])
			.map_err(Into::into)
	}

	fn fetch_session(&self, id: &str) -> Result<Option<Session>> {
		self.conn
			.query_row(
				"SELECT id, title, provider, base_url, model, cwd, system_prompt,
				        options_json, created_at, updated_at
				 FROM sessions WHERE id = ?1",
				params![id],
				|row| {
					Ok(Session {
						id: row.get(0)?,
						title: row.get(1)?,
						provider: row.get(2)?,
						base_url: row.get(3)?,
						model: row.get(4)?,
						cwd: row.get(5)?,
						system_prompt: row.get(6)?,
						options_json: row.get(7)?,
						created_at: row.get(8)?,
						updated_at: row.get(9)?,
					})
				},
			)
			.optional()
			.map_err(Into::into)
	}

	fn load_messages(&self, session_id: &str) -> Result<Vec<StoredMessage>> {
		let mut stmt = self.conn.prepare(
			"SELECT seq, role, content, reasoning_content, tool_calls_json,
			        tool_call_id, tool_name, is_error
			 FROM messages WHERE session_id = ?1 ORDER BY seq",
		)?;
		let rows = stmt.query_map(params![session_id], |row| {
			Ok(StoredMessage {
				seq: row.get(0)?,
				role: row.get(1)?,
				content: row.get(2)?,
				reasoning_content: row.get(3)?,
				tool_calls_json: row.get(4)?,
				tool_call_id: row.get(5)?,
				tool_name: row.get(6)?,
				is_error: row.get::<_, i64>(7)? != 0,
			})
		})?;
		rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
	}

	fn resolve_session_id(&self, target: &str) -> Result<String> {
		let target = target.trim();
		if target.is_empty() {
			bail!("session id must not be empty");
		}
		if target.eq_ignore_ascii_case("latest") {
			return self
				.conn
				.query_row(
					"SELECT id FROM sessions ORDER BY updated_at DESC, id DESC LIMIT 1",
					[],
					|row| row.get::<_, String>(0),
				)
				.optional()?
				.ok_or_else(|| anyhow!("no saved sessions yet"));
		}

		let exact = self
			.conn
			.query_row(
				"SELECT id FROM sessions WHERE id = ?1",
				params![target],
				|row| row.get::<_, String>(0),
			)
			.optional()?;
		if let Some(id) = exact {
			return Ok(id);
		}

		let mut stmt = self.conn.prepare(
			"SELECT id FROM sessions
			 WHERE substr(id, 1, length(?1)) = ?1
			 ORDER BY updated_at DESC, id DESC
			 LIMIT 10",
		)?;
		let matches = stmt
			.query_map(params![target], |row| row.get::<_, String>(0))?
			.collect::<rusqlite::Result<Vec<_>>>()?;
		match matches.len() {
			0 => bail!("session '{}' not found", target),
			1 => Ok(matches.into_iter().next().expect("one match")),
			_ => bail!(
				"session prefix '{}' is ambiguous: {}",
				target,
				matches.join(", ")
			),
		}
	}

	/// A crash between saving an assistant `tool_calls` message and its results would
	/// leave a transcript the API rejects. Complete the trailing round with synthetic
	/// error results so the session stays resumable.
	fn repair_interrupted_tool_calls(
		&self,
		session_id: &str,
		messages: &mut Vec<StoredMessage>,
	) -> Result<()> {
		let Some(assistant_idx) = messages
			.iter()
			.rposition(|m| m.role == "assistant" && m.tool_calls_json.is_some())
		else {
			return Ok(());
		};

		// Only the trailing tool round can be incomplete. If later conversational
		// messages exist, this session was already repaired or is malformed; leave it.
		if messages[assistant_idx + 1..]
			.iter()
			.any(|m| m.role != "tool")
		{
			return Ok(());
		}

		let tool_calls_json = messages[assistant_idx]
			.tool_calls_json
			.as_deref()
			.expect("checked above");
		let calls = parse_tool_calls(tool_calls_json)?;
		if calls.is_empty() {
			return Ok(());
		}

		let answered: HashSet<String> = messages[assistant_idx + 1..]
			.iter()
			.filter_map(|m| m.tool_call_id.clone())
			.collect();
		let mut next_seq = messages.iter().map(|m| m.seq).max().unwrap_or(-1) + 1;

		for (call_id, name) in calls {
			if answered.contains(&call_id) {
				continue;
			}
			let content = format!(
				"[tool error: {}] interrupted before the tool result was saved",
				name
			);
			self.conn.execute(
				"INSERT INTO messages
				 (session_id, seq, role, content, tool_call_id, tool_name, is_error)
				 VALUES (?1, ?2, 'tool', ?3, ?4, ?5, 1)",
				params![session_id, next_seq, content, call_id, name],
			)?;
			messages.push(StoredMessage {
				seq: next_seq,
				role: "tool".to_string(),
				content: Some(content),
				reasoning_content: None,
				tool_calls_json: None,
				tool_call_id: Some(call_id),
				tool_name: Some(name),
				is_error: true,
			});
			next_seq += 1;
		}

		Ok(())
	}
}

fn migrate(conn: &mut Connection) -> Result<()> {
	let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
	let latest = MIGRATIONS.last().map(|(v, _)| *v).unwrap_or(0);
	if version > latest {
		bail!(
			"database schema version {} is newer than this binary supports ({})",
			version,
			latest
		);
	}

	for &(target, sql) in MIGRATIONS.iter().filter(|entry| entry.0 > version) {
		let tx = conn.transaction()?;
		tx.execute_batch(sql)
			.with_context(|| format!("applying migration {}", target))?;
		tx.pragma_update(None, "user_version", target)?;
		tx.commit()?;
	}
	Ok(())
}

fn derive_title(text: &str) -> String {
	let line = text
		.lines()
		.find(|line| !line.trim().is_empty())
		.unwrap_or("")
		.trim();
	let mut title: String = line.chars().take(DEFAULT_TITLE_LEN).collect();
	if line.chars().count() > DEFAULT_TITLE_LEN {
		title.push('…');
	}
	title
}

fn parse_tool_calls(json: &str) -> Result<Vec<(String, String)>> {
	let value: Value = serde_json::from_str(json).context("invalid tool_calls JSON")?;
	let Some(calls) = value.as_array() else {
		return Ok(Vec::new());
	};
	Ok(calls
		.iter()
		.filter_map(|call| {
			let id = call.get("id")?.as_str()?.to_string();
			let name = call.get("function")?.get("name")?.as_str()?.to_string();
			Some((id, name))
		})
		.collect())
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::path::PathBuf;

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
			assert_eq!(version, 1);
		}
		{
			let store = Store::open(tmp.db()).unwrap();
			let version: i64 = store
				.conn
				.pragma_query_value(None, "user_version", |row| row.get(0))
				.unwrap();
			assert_eq!(version, 1);
		}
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
	fn title_is_truncated_on_char_boundaries() {
		let long = "é".repeat(100);
		let title = derive_title(&format!("{}\nignored", long));
		assert_eq!(title.chars().count(), DEFAULT_TITLE_LEN + 1);
		assert!(title.ends_with('…'));
	}
}