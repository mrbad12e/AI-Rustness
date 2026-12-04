use super::*;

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
	let note = store
		.add_note(None, kind, body, subject)
		.map_err(|e| e.to_string())?;
	Ok(format!(
		"Recorded note {} [{}]. Notes are not injected later; search them with note_search.",
		short_session(&note.id),
		note.kind
	))
}

pub(super) fn note_search(query: &str, limit: usize) -> Result<String, String> {
	let store = knowledge_store()?;
	let hits = store.search_notes(query, limit).map_err(|e| e.to_string())?;
	if hits.is_empty() {
		let total = store.count_notes().unwrap_or(0);
		return Ok(format!(
			"No note matches '{query}' ({total} notes stored)."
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

