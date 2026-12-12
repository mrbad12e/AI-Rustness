//! Tests for the optional embedding index.
//!
//! The index is optional by construction, so half of these pin exactly that: with
//! nothing written, the three text search paths must answer as they did before, and
//! a stale or foreign-source vector must never be offered as a hit.

use crate::{
	EmbeddingKind, EmbeddingSource, EmbeddingTarget, Memory, MemoryStore, NewMessage, NewSession,
	Store,
};

/// A store with one session, so message candidates exist.
fn store_with_session() -> (Store, String) {
	let mut store = Store::open_in_memory().unwrap();
	let session = store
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
		.id;
	(store, session)
}

fn source() -> EmbeddingSource {
	EmbeddingSource::new("http://localhost/v1", "embed-small")
}

/// A vector whose direction is decided by `angle`, so two of them can be "close" or
/// "far" without needing a real embedding model.
fn vector_at(angle: f32) -> Vec<f32> {
	vec![angle.cos(), angle.sin()]
}

fn target(kind: EmbeddingKind, row_id: &str, text: &str) -> EmbeddingTarget {
	EmbeddingTarget {
		kind,
		row_id: row_id.to_string(),
		text: text.to_string(),
	}
}

/// A memory entry as the filesystem would hand it over.
fn memory() -> Memory {
	Memory {
		id: "mem-1".to_string(),
		scope: "global".to_string(),
		project: String::new(),
		kind: "gotcha".to_string(),
		body: "bwrap masks the home directory".to_string(),
		subject: "crates/tools/src/sandbox.rs".to_string(),
		summary: String::new(),
		merged_from: Vec::new(),
		source_note: None,
		created_at: "2026-01-01T00:00:00.000Z".to_string(),
		updated_at: "2026-01-01T00:00:00.000Z".to_string(),
		path: String::new(),
	}
}

#[test]
fn an_empty_index_changes_nothing_about_the_text_search_paths() {
	// The whole point of "optional": a database with no `[embedding]` section must
	// behave exactly as it did before this migration existed.
	let (mut store, session) = store_with_session();
	store
		.append_message(
			&session,
			1,
			&NewMessage::user("the parser overflows on nested lists"),
		)
		.unwrap();

	assert_eq!(store.embedding_stats(EmbeddingKind::Message).unwrap(), (0, 0));
	assert!(
		store
			.stored_embeddings(EmbeddingKind::Message)
			.unwrap()
			.is_empty()
	);
	// BM25 still answers, with no vector involved.
	assert_eq!(store.recall("parser", 5).unwrap().len(), 1);
	// And a vector search over nothing is empty rather than an error.
	assert!(
		store
			.search_embeddings(EmbeddingKind::Message, &source(), &vector_at(0.0), 5)
			.unwrap()
			.is_empty()
	);
}

#[test]
fn a_stored_vector_is_ranked_by_cosine_similarity() {
	let (mut store, session) = store_with_session();
	store
		.append_message(&session, 1, &NewMessage::user("nearest neighbour text"))
		.unwrap();
	store
		.append_message(&session, 2, &NewMessage::user("further away text"))
		.unwrap();

	let candidates = store
		.embedding_candidates(EmbeddingKind::Message, &source(), 10)
		.unwrap();
	assert_eq!(candidates.len(), 2);
	let ids: Vec<String> = candidates.iter().map(|c| c.row_id.clone()).collect();
	// `create_session` writes the `seq = 0` system prompt, so the first *user* row is
	// id 2; the ordering is by message id, which is insertion order.
	assert_eq!(ids.len(), 2);
	assert_eq!(candidates[0].text, "nearest neighbour text");
	store
		.put_embedding(
			&target(EmbeddingKind::Message, &ids[0], &candidates[0].text),
			&source(),
			&vector_at(0.0),
		)
		.unwrap();
	store
		.put_embedding(
			&target(EmbeddingKind::Message, &ids[1], &candidates[1].text),
			&source(),
			&vector_at(1.5),
		)
		.unwrap();

	let hits = store
		.search_embeddings(EmbeddingKind::Message, &source(), &vector_at(0.01), 5)
		.unwrap();
	assert_eq!(hits.len(), 2);
	// The near-identical direction wins.
	assert_eq!(hits[0].row_id, ids[0]);
	assert_eq!(hits[0].kind, EmbeddingKind::Message);
	assert!(hits[0].score > hits[1].score, "{hits:?}");
}

#[test]
fn a_vector_from_another_source_is_never_a_hit() {
	// Two embedding models produce vectors that are not comparable — their
	// dimensions may not even match. Mixing them answers every query with a
	// plausible-looking score from the wrong space.
	let (mut store, session) = store_with_session();
	store
		.append_message(&session, 1, &NewMessage::user("some embedded text"))
		.unwrap();
	let id = store
		.embedding_candidates(EmbeddingKind::Message, &source(), 10)
		.unwrap()[0]
		.row_id
		.clone();
	// Same model name, different endpoint: also not comparable.
	store
		.put_embedding(
			&target(EmbeddingKind::Message, &id, "some embedded text"),
			&EmbeddingSource::new("http://other-host/v1", "embed-small"),
			&vector_at(0.0),
		)
		.unwrap();

	assert!(
		store
			.search_embeddings(EmbeddingKind::Message, &source(), &vector_at(0.0), 5)
			.unwrap()
			.is_empty()
	);
	// The corpus is still reported, so `/doctor` can say which model made it rather
	// than leaving a silently unmatched index.
	let stored = store.stored_embeddings(EmbeddingKind::Message).unwrap();
	assert_eq!(stored.len(), 1);
	assert!(stored[0].source.contains("other-host"), "{:?}", stored[0]);
}

#[test]
fn editing_a_note_marks_its_vector_stale_and_stale_hits_are_skipped() {
	// A note body is the one text under the index that changes in place. Its vector
	// must stop being trusted, or the excerpt shown to the model would contradict
	// the score that found it.
	let store = Store::open_in_memory().unwrap();
	let note = store.add_note(None, "fact", "the port is 8080", "").unwrap();
	let candidate = store
		.embedding_candidates(EmbeddingKind::Note, &source(), 10)
		.unwrap()
		.pop()
		.expect("a fresh note is a candidate");
	assert_eq!(candidate.row_id, note.id);
	store
		.put_embedding(
			&target(EmbeddingKind::Note, &note.id, &candidate.text),
			&source(),
			&vector_at(0.0),
		)
		.unwrap();
	assert_eq!(store.embedding_stats(EmbeddingKind::Note).unwrap(), (1, 0));
	// The text is now embedded, so it is no longer a candidate.
	assert!(
		store
			.embedding_candidates(EmbeddingKind::Note, &source(), 10)
			.unwrap()
			.is_empty()
	);

	store
		.conn
		.execute(
			"UPDATE notes SET body = 'the port is 9090' WHERE id = ?1",
			[&note.id],
		)
		.unwrap();

	// The trigger wrote the stale marker rather than deleting the row, so the index
	// reports work to do instead of pretending the corpus is complete.
	assert_eq!(store.embedding_stats(EmbeddingKind::Note).unwrap(), (1, 1));
	assert!(
		store
			.search_embeddings(EmbeddingKind::Note, &source(), &vector_at(0.0), 5)
			.unwrap()
			.is_empty(),
		"a stale vector must not be offered as a hit"
	);
	// And the changed text is a candidate again.
	let again = store
		.embedding_candidates(EmbeddingKind::Note, &source(), 10)
		.unwrap();
	assert_eq!(again.len(), 1);
	assert!(again[0].text.contains("9090"), "{:?}", again[0]);
}

#[test]
fn a_hit_bump_does_not_invalidate_a_note_vector() {
	// `bump_note_hits` updates the row on every search. A trigger watching the whole
	// row rather than `body` would invalidate the vector of a note nobody edited, so
	// searching would destroy the index that answered the search.
	let store = Store::open_in_memory().unwrap();
	let note = store
		.add_note(None, "fact", "unused facts get retired", "")
		.unwrap();
	store
		.put_embedding(
			&target(EmbeddingKind::Note, &note.id, "unused facts get retired"),
			&source(),
			&vector_at(0.0),
		)
		.unwrap();
	store
		.bump_note_hits(std::slice::from_ref(&note.id))
		.unwrap();
	assert_eq!(store.embedding_stats(EmbeddingKind::Note).unwrap(), (1, 0));
}

#[test]
fn deleting_a_note_or_a_session_takes_its_vectors_with_it() {
	let (mut store, session) = store_with_session();
	store
		.append_message(&session, 1, &NewMessage::user("a message to embed"))
		.unwrap();
	let note = store
		.add_note(Some(&session), "fact", "a note to embed", "")
		.unwrap();
	let row_id = store
		.embedding_candidates(EmbeddingKind::Message, &source(), 10)
		.unwrap()[0]
		.row_id
		.clone();
	store
		.put_embedding(
			&target(EmbeddingKind::Message, &row_id, "a message to embed"),
			&source(),
			&vector_at(0.0),
		)
		.unwrap();
	store
		.put_embedding(
			&target(EmbeddingKind::Note, &note.id, "a note to embed"),
			&source(),
			&vector_at(0.0),
		)
		.unwrap();

	// Superseding is a soft delete: the row stays, so its vector may stay too.
	store.supersede_note(&note.id, "memory-1").unwrap();
	assert_eq!(store.embedding_stats(EmbeddingKind::Note).unwrap().0, 1);
	store
		.conn
		.execute("DELETE FROM notes WHERE id = ?1", [&note.id])
		.unwrap();
	assert_eq!(store.embedding_stats(EmbeddingKind::Note).unwrap().0, 0);

	// Deleting the session cascades to messages, which cascades to their vectors.
	store.delete_session(&session).unwrap();
	assert_eq!(store.embedding_stats(EmbeddingKind::Message).unwrap().0, 0);
}

#[test]
fn candidates_exclude_system_boilerplate_and_rows_with_no_text() {
	// The `seq = 0` prompt is identical in every session, so embedding it would put
	// one perfect match in front of every query about the harness itself — the same
	// reason `messages_fts` excludes it.
	let (mut store, session) = store_with_session();
	// `create_session` already wrote the session's own `seq = 0` system prompt, which
	// is exactly the row the index must skip.
	store
		.append_message(
			&session,
			1,
			&NewMessage::assistant(Some("a real answer"), None, None),
		)
		.unwrap();
	let candidates = store
		.embedding_candidates(EmbeddingKind::Message, &source(), 10)
		.unwrap();
	let texts: Vec<&str> = candidates.iter().map(|c| c.text.as_str()).collect();
	assert_eq!(texts, vec!["a real answer"], "{texts:?}");
}

#[test]
fn re_embedding_the_same_row_replaces_its_vector_instead_of_failing() {
	// A retried pass must not die on the primary key, and a rebuild has to be one
	// statement rather than per-row surgery.
	let (mut store, session) = store_with_session();
	store
		.append_message(&session, 1, &NewMessage::user("replace me"))
		.unwrap();
	let id = store
		.embedding_candidates(EmbeddingKind::Message, &source(), 10)
		.unwrap()[0]
		.row_id
		.clone();
	for angle in [0.0_f32, 1.0] {
		store
			.put_embedding(
				&target(EmbeddingKind::Message, &id, "replace me"),
				&source(),
				&vector_at(angle),
			)
			.unwrap();
	}
	assert_eq!(store.embedding_stats(EmbeddingKind::Message).unwrap().0, 1);
	let hits = store
		.search_embeddings(EmbeddingKind::Message, &source(), &vector_at(1.0), 5)
		.unwrap();
	assert!((hits[0].score - 1.0).abs() < 1e-6, "{hits:?}");
}

#[test]
fn an_unencodable_vector_is_refused_rather_than_stored() {
	let (mut store, session) = store_with_session();
	store
		.append_message(&session, 1, &NewMessage::user("anything"))
		.unwrap();
	let error = store
		.put_embedding(
			&target(EmbeddingKind::Message, "1", "anything"),
			&source(),
			&[],
		)
		.unwrap_err()
		.to_string();
	assert!(error.contains("finite"), "{error}");
	assert_eq!(store.embedding_stats(EmbeddingKind::Message).unwrap().0, 0);
}

#[test]
fn clearing_one_kind_leaves_the_others() {
	let store = Store::open_in_memory().unwrap();
	let note = store
		.add_note(None, "fact", "clearing is per kind", "")
		.unwrap();
	store
		.put_embedding(
			&target(EmbeddingKind::Note, &note.id, "clearing is per kind"),
			&source(),
			&vector_at(0.0),
		)
		.unwrap();
	store
		.put_embedding(
			&target(EmbeddingKind::Memory, "mem-1", "a memory"),
			&source(),
			&vector_at(0.0),
		)
		.unwrap();

	assert_eq!(store.clear_embeddings(Some(EmbeddingKind::Note)).unwrap(), 1);
	assert_eq!(store.embedding_stats(EmbeddingKind::Note).unwrap().0, 0);
	assert_eq!(store.embedding_stats(EmbeddingKind::Memory).unwrap().0, 1);
	assert_eq!(store.clear_embeddings(None).unwrap(), 1);
	assert_eq!(store.embedding_stats(EmbeddingKind::Memory).unwrap().0, 0);
}

#[test]
fn memory_candidates_come_from_the_files_but_the_database_decides_freshness() {
	// Curated memory is Markdown on disk, so there is nothing to join against: the
	// set comes from the filesystem and the database answers "is this id current?".
	let store = Store::open_in_memory().unwrap();
	let entries = vec![memory()];

	let missing = store
		.missing_memory_embeddings(&entries, &source())
		.unwrap();
	assert_eq!(missing.len(), 1);
	// The subject and kind are part of the embedded text: a query naming a path has
	// to reach an entry filed under it, and `gotcha` is a word people search by.
	assert!(missing[0].text.contains("sandbox.rs"), "{:?}", missing[0]);
	assert!(missing[0].text.contains("gotcha"), "{:?}", missing[0]);

	store
		.put_embedding(
			&target(EmbeddingKind::Memory, "mem-1", &missing[0].text),
			&source(),
			&vector_at(0.0),
		)
		.unwrap();
	assert!(
		store
			.missing_memory_embeddings(&entries, &source())
			.unwrap()
			.is_empty()
	);

	// A hand-edited body is picked up with no trigger at all: there is no row to
	// trigger on, so the hash comparison is the whole freshness check.
	let edited = vec![Memory {
		body: "bwrap masks the whole home directory".to_string(),
		..memory()
	}];
	assert_eq!(
		store
			.missing_memory_embeddings(&edited, &source())
			.unwrap()
			.len(),
		1
	);
}

#[test]
fn embeddable_text_of_a_real_file_names_the_scope_fields() {
	// Uses the real `MemoryStore` and the real `Memory`, so the field layout this
	// module reads cannot drift from the struct `store` writes.
	let dir = std::env::temp_dir().join(format!(
		"my-rust-harness-embed-{}",
		std::process::id()
	));
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).unwrap();
	let memories = MemoryStore::with_home(dir.to_string_lossy().to_string(), dir.clone());
	let added = memories
		.add_full(
			"project",
			"decision",
			"memory stays in files so it can be diffed",
			"crates/store/src/memory",
			None,
			"memory is files",
		)
		.expect("write a memory");
	let text = crate::embeddings::embeddable_memory(&added);
	assert!(text.contains("crates/store/src/memory"), "{text}");
	assert!(text.contains("[decision]"), "{text}");
	assert!(text.contains("diffed"), "{text}");
	// The summary is prompt-visible metadata, not part of the fact, so it is not
	// embedded: it would make every entry that shares a summary match each other.
	assert!(!text.contains("memory is files"), "{text}");
	let _ = std::fs::remove_dir_all(&dir);
}
