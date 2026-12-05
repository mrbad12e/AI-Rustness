use std::cell::RefCell;

use super::*;

thread_local! {
	/// The delegation run (root session id) this thread's `note_*` tools tag and
	/// search. Set by `chat::run_turn` around each `spawn_blocking` tool call.
	///
	/// A thread-local rather than a process-wide handle: `execute_tool` runs on a
	/// blocking-pool thread, and one turn is the unit that owns the scope. `None`
	/// means "no run context", which keeps direct/test callers and any tool call
	/// made outside a turn behaving exactly as before.
	static NOTE_SCOPE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Run `body` with notes attributed to `run`, the root session id shared by the
/// leader and every sub-agent it delegated to.
///
/// This is what makes notes a *shared bus* inside one delegation tree: the leader
/// and its children all tag and search the same run, so a later sub-agent can
/// find what an earlier one recorded. `None` leaves a note untagged, which is
/// the historical behaviour.
pub fn with_note_scope<R>(run: Option<&str>, body: impl FnOnce() -> R) -> R {
	struct Reset(Option<String>);
	impl Drop for Reset {
		fn drop(&mut self) {
			NOTE_SCOPE.with(|cell| *cell.borrow_mut() = self.0.take());
		}
	}

	let previous = NOTE_SCOPE.with(|cell| cell.borrow().clone());
	NOTE_SCOPE.with(|cell| *cell.borrow_mut() = run.map(str::to_string));
	let _reset = Reset(previous);
	body()
}

fn note_scope() -> Option<String> {
	NOTE_SCOPE.with(|cell| cell.borrow().clone())
}

/// Database path for the knowledge tools (`recall`, `note_*`, `memory_*`).
///
/// Set once at startup by the binary, mirroring how the TODO list reaches the
/// tools. A process-wide handle rather than a parameter keeps `execute_tool`'s
/// signature stable and lets the tool functions stay plain functions; tests point
/// it at a temporary database.
pub(super) static KNOWLEDGE_DB: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Point the knowledge tools at a database. Only the first call has an effect,
/// so a test cannot be redirected mid-run by another test in the same process.
pub fn set_knowledge_db(path: impl Into<std::path::PathBuf>) -> bool {
	KNOWLEDGE_DB.set(path.into()).is_ok()
}

/// Open the configured knowledge database. Each call opens its own connection:
/// tools run inside `spawn_blocking` and `Store` is not `Sync`, so sharing one
/// connection across threads is not an option.
pub(super) fn knowledge_store() -> Result<store::Store, String> {
	let path = KNOWLEDGE_DB.get().ok_or(
		"this tool needs the harness database, but none is configured in this build",
	)?;
	store::Store::open(path).map_err(|error| format!("opening {}: {}", path.display(), error))
}

pub(super) fn recall(query: &str, limit: usize) -> Result<String, String> {
	let store = knowledge_store()?;
	let hits = store.recall(query, limit).map_err(|e| e.to_string())?;
	if hits.is_empty() {
		// Distinguishing "no match" from "nothing indexed" matters: the second
		// means the search cannot be trusted yet.
		let indexed = store.message_index_count().unwrap_or(0);
		if indexed == 0 {
			return Ok(format!(
				"No messages are indexed yet (the transcript index is empty), so nothing can match '{query}'."
			));
		}
		return Ok(format!("No stored message matches '{query}' ({indexed} messages indexed)."));
	}
	let mut out = format!("{} match(es) for '{query}':\n", hits.len());
	for hit in &hits {
		out.push_str(&format!(
			"\n--- session {} ({}) | {} | seq {} | {}\n{}\n",
			short_session(&hit.session_id),
			if hit.title.is_empty() { "untitled" } else { &hit.title },
			hit.role,
			hit.seq,
			hit.created_at,
			hit.excerpt
		));
	}
	Ok(out)
}

pub(super) fn short_session(id: &str) -> String {
	let digits: String = id.chars().filter(|c| c.is_ascii_hexdigit()).take(8).collect();
	if digits.is_empty() { id.to_string() } else { digits }
}

pub(super) fn note_add(kind: &str, body: &str, subject: &str) -> Result<String, String> {
	let store = knowledge_store()?;
	let run = note_scope();
	let note = store
		.add_note(run.as_deref(), kind, body, subject)
		.map_err(|e| e.to_string())?;
	let shared = if run.is_some() {
		" It is tagged with this delegation run, so the leader and the other sub-agents can find it with note_search scope \"run\"."
	} else {
		""
	};
	Ok(format!(
		"Recorded note {} [{}]. Notes are not injected later; search them with note_search.{shared}",
		short_session(&note.id),
		note.kind
	))
}

/// Which notes `note_search` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoteSearchScope {
	/// Every live note, from every session (the historical behaviour).
	All,
	/// The current delegation run plus untagged notes.
	Run,
}

pub(super) fn note_search(
	query: &str,
	limit: usize,
	scope: NoteSearchScope,
) -> Result<String, String> {
	let store = knowledge_store()?;
	let run = match scope {
		NoteSearchScope::All => None,
		NoteSearchScope::Run => note_scope(),
	};
	let hits = store
		.search_notes_scoped(query, limit, run.as_deref())
		.map_err(|e| e.to_string())?;
	if hits.is_empty() {
		let total = store.count_notes().unwrap_or(0);
		let which = if run.is_some() {
			" in this run"
		} else {
			""
		};
		return Ok(format!(
			"No note matches '{query}'{which} ({total} notes stored)."
		));
	}
	let mut out = format!("{} note(s) match '{query}':\n", hits.len());
	for hit in &hits {
		out.push_str(&format!(
			"\n- {} [{}]{}: {}\n",
			short_session(&hit.note.id),
			hit.note.kind,
			if hit.note.subject.is_empty() {
				String::new()
			} else {
				format!(" ({})", hit.note.subject)
			},
			hit.note.body
		));
	}
	Ok(out)
}

