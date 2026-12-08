//! Tests for the dreaming (curation) pass.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{
	Candidate, Memory, MemoryStore, Note, Store, Verdict, apply, build_prompt, parse_json_verdicts,
	parse_verdicts, select_candidates,
};

/// A project directory that deletes itself when the test ends.
///
/// These tests used to leave one `harness-*` directory behind per test, so a
/// handful of `cargo test` runs filled `/tmp` with empty folders that nothing ever
/// pruned. Cleaning up here costs nothing and needs no dependency.
struct Scratch(PathBuf);

impl Deref for Scratch {
	type Target = Path;

	fn deref(&self) -> &Path {
		&self.0
	}
}

impl AsRef<Path> for Scratch {
	fn as_ref(&self) -> &Path {
		&self.0
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		// A failed cleanup must not turn a passing assertion into a panic while
		// unwinding from a failing one.
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

/// Memory is files, so each test gets its own project directory.
fn project() -> Scratch {
	static COUNTER: AtomicUsize = AtomicUsize::new(0);
	let dir = std::env::temp_dir().join(format!(
		"harness-dream-{}-{}",
		std::process::id(),
		COUNTER.fetch_add(1, Ordering::Relaxed)
	));
	std::fs::create_dir_all(&dir).unwrap();
	Scratch(dir)
}

fn memory_for(dir: &std::path::Path) -> MemoryStore {
	// A home *inside* the project dir, so each test's global entries are private to
	// it; sharing one would let a promoted global leak into an unrelated test.
	MemoryStore::with_home(dir.to_string_lossy().to_string(), dir.join("home"))
}

fn note(id: &str, subject: &str, body: &str) -> Note {
	Note {
		id: id.to_string(),
		session_id: None,
		kind: "fact".to_string(),
		body: body.to_string(),
		subject: subject.to_string(),
		created_at: "2026-01-01T00:00:00.000Z".to_string(),
		hits: 0,
		superseded_by: None,
	}
}

fn candidate(id: &str, subject: &str, body: &str, related: Vec<Memory>) -> Candidate {
	Candidate {
		note: note(id, subject, body),
		related,
	}
}

fn candidates() -> Vec<Candidate> {
	vec![
		candidate("n1", "", "cargo test takes 40s", vec![]),
		candidate("n2", "crates/tools", "bash runs under bwrap", vec![]),
		candidate("n3", "", "was debugging the parser", vec![]),
	]
}

#[test]
fn promote_merge_and_discard_are_parsed() {
	let reply = "\
PROMOTE 1 | fact | cargo test takes about 40 seconds on this machine
MERGE 2 INTO memory-abc | gotcha | bash runs under bwrap, so its /tmp is private
DISCARD 3 | task-local progress note
";
	let verdicts = parse_verdicts(reply, &candidates());
	assert_eq!(verdicts.len(), 3, "{verdicts:?}");
	assert_eq!(
		verdicts[0],
		Verdict::Promote {
			note_id: "n1".to_string(),
			body: "cargo test takes about 40 seconds on this machine".to_string(),
			kind: "fact".to_string(),
			merge_into: None,
		}
	);
	assert_eq!(
		verdicts[1],
		Verdict::Promote {
			note_id: "n2".to_string(),
			body: "bash runs under bwrap, so its /tmp is private".to_string(),
			kind: "gotcha".to_string(),
			merge_into: Some("memory-abc".to_string()),
		}
	);
	assert!(matches!(verdicts[2], Verdict::Discard { ref note_id, .. } if note_id == "n3"));
}

#[test]
fn markdown_bullets_and_lowercase_are_tolerated() {
	// Models wrap answers in lists regardless of instructions; rejecting those
	// would make the pass silently do nothing.
	let reply = "- promote 1 | fact | the build is quiet\n* DISCARD 3 | noise\n";
	let verdicts = parse_verdicts(reply, &candidates());
	assert_eq!(verdicts.len(), 2, "{verdicts:?}");
}

#[test]
fn malformed_lines_are_skipped_rather_than_guessed() {
	// A garbled reply must not become permanent memory.
	let reply = "\
PROMOTE 1
PROMOTE x | fact | not a number
PROMOTE 9 | fact | out of range
PROMOTE 2 | fact |
PROMOTE 2 | | missing kind falls back to fact
I think note 3 is fine.
";
	let verdicts = parse_verdicts(reply, &candidates());
	assert_eq!(verdicts.len(), 1, "{verdicts:?}");
	assert_eq!(
		verdicts[0],
		Verdict::Promote {
			note_id: "n2".to_string(),
			body: "missing kind falls back to fact".to_string(),
			kind: "fact".to_string(),
			merge_into: None,
		}
	);
}

#[test]
fn only_the_first_verdict_for_a_note_is_used() {
	let reply = "DISCARD 1 | first\nPROMOTE 1 | fact | second\n";
	let verdicts = parse_verdicts(reply, &candidates());
	assert_eq!(verdicts.len(), 1);
	assert!(matches!(verdicts[0], Verdict::Discard { .. }));
}

#[test]
fn a_json_answer_is_read_when_no_line_parses() {
	// Regression: a model that answered in JSON produced zero verdicts, so the
	// whole pass failed with "no usable verdicts" even though every fact was
	// present and actionable.
	let reply = r#"[
		{"note": 1, "action": "promote", "kind": "fact", "body": "cargo test takes about 40 seconds"},
		{"note": 2, "action": "merge", "merge_into": "memory-abc", "kind": "gotcha", "body": "bash runs under bwrap"},
		{"note": 3, "action": "discard", "reason": "task-local progress note"}
	]"#;
	let verdicts = parse_verdicts(reply, &candidates());
	assert_eq!(verdicts.len(), 3, "{verdicts:?}");
	assert_eq!(
		verdicts[0],
		Verdict::Promote {
			note_id: "n1".to_string(),
			body: "cargo test takes about 40 seconds".to_string(),
			kind: "fact".to_string(),
			merge_into: None,
		}
	);
	assert_eq!(
		verdicts[1],
		Verdict::Promote {
			note_id: "n2".to_string(),
			body: "bash runs under bwrap".to_string(),
			kind: "gotcha".to_string(),
			merge_into: Some("memory-abc".to_string()),
		}
	);
	assert!(matches!(verdicts[2], Verdict::Discard { ref note_id, .. } if note_id == "n3"));
}

#[test]
fn a_fenced_json_answer_and_a_wrapper_object_are_read() {
	// Models fence JSON and wrap it in an object; both are the same answer.
	let reply = "Here is my curation:\n```json\n{\"verdicts\": [{\"id\": \"n1\", \"verdict\": \"PROMOTE\", \"body\": \"the build is quiet\"}]}\n```\n";
	let verdicts = parse_verdicts(reply, &candidates());
	assert_eq!(verdicts.len(), 1, "{verdicts:?}");
	assert!(matches!(verdicts[0], Verdict::Promote { ref note_id, .. } if note_id == "n1"));
}

#[test]
fn a_compact_note_to_decision_map_is_read() {
	// The terse shape: keys are the prompt's note numbers, values the decision.
	// A bare `"promote"` has no body, so there is nothing durable to write and it
	// is dropped rather than promoted as an empty fact; the object form carries
	// one. That is the same conservatism as the line format's `PROMOTE 2 | fact |`.
	let reply = r#"{
		"1": "promote",
		"2": {"action": "promote", "kind": "gotcha", "body": "the build is quiet"},
		"3": {"action": "discard", "reason": "noise"}
	}"#;
	let verdicts = parse_json_verdicts(reply, &candidates());
	assert_eq!(verdicts.len(), 2, "{verdicts:?}");
	assert_eq!(
		verdicts[0],
		Verdict::Promote {
			note_id: "n2".to_string(),
			body: "the build is quiet".to_string(),
			kind: "gotcha".to_string(),
			merge_into: None,
		}
	);
	assert!(matches!(verdicts[1], Verdict::Discard { ref note_id, .. } if note_id == "n3"));
}

#[test]
fn json_verdicts_refer_to_notes_by_id_as_well_as_by_index() {
	let reply = r#"[{"note_id": "n2", "action": "discard", "reason": "known by id"}]"#;
	let verdicts = parse_verdicts(reply, &candidates());
	assert_eq!(verdicts.len(), 1, "{verdicts:?}");
	assert_eq!(verdicts[0].note_id(), "n2");
}

#[test]
fn the_line_format_wins_over_json_when_both_parse() {
	// The instructed format must not be shadowed by the fallback.
	let reply = "PROMOTE 1 | fact | from a line\n";
	let verdicts = parse_verdicts(reply, &candidates());
	assert_eq!(verdicts.len(), 1, "{verdicts:?}");
	assert_eq!(
		verdicts[0],
		Verdict::Promote {
			note_id: "n1".to_string(),
			body: "from a line".to_string(),
			kind: "fact".to_string(),
			merge_into: None,
		}
	);
}

#[test]
fn unusable_json_still_reports_nothing_rather_than_guessing() {
	// The caller treats an empty list as a failed pass, so this must stay empty:
	// silently promoting from an unreadable reply is the one outcome worse than
	// doing nothing.
	for reply in [
		r#"[{"note": 1, "action": "promote"}]"#,   // no body
		r#"[{"note": 9, "action": "promote", "body": "out of range"}]"#,
		r#"[{"note": 1, "action": "maybe", "body": "unknown action"}]"#,
		r#"{"unrelated": true}"#,
		"not json at all",
	] {
		assert!(
			parse_verdicts(reply, &candidates()).is_empty(),
			"{reply} produced a verdict"
		);
	}
}

#[test]
fn prompt_numbers_notes_and_shows_related_memory() {
	let prompt = build_prompt(&candidates());
	assert!(prompt.contains("[1]"), "{prompt}");
	assert!(prompt.contains("[3]"), "{prompt}");
	assert!(prompt.contains("cargo test takes 40s"), "{prompt}");
	// Without the existing memory the model cannot choose MERGE over a duplicate.
	let with_related = build_prompt(&[candidate(
		"n1",
		"",
		"cargo test takes 40s",
		vec![Memory {
			id: "m1".to_string(),
			scope: "global".to_string(),
			project: String::new(),
			kind: "fact".to_string(),
			body: "cargo test takes 40 seconds".to_string(),
			subject: String::new(),
			summary: String::new(),
			merged_from: Vec::new(),
			source_note: None,
			created_at: String::new(),
			updated_at: String::new(),
			path: String::new(),
		}],
	)]);
	assert!(with_related.contains("related memory"), "{with_related}");
	assert!(with_related.contains("m1"), "{with_related}");
}

#[test]
fn promotion_creates_memory_and_supersedes_the_note() {
	let store = Store::open_in_memory().unwrap();
	let dir = project();
	let memory = memory_for(&dir);
	let note = store
		.add_note(None, "fact", "cargo test takes 40s", "")
		.unwrap();
	let candidates = vec![Candidate {
		note: note.clone(),
		related: vec![],
	}];
	let verdicts = vec![Verdict::Promote {
		note_id: note.id.clone(),
		body: "cargo test takes about 40s".to_string(),
		kind: "fact".to_string(),
		merge_into: None,
	}];

	let applied = apply(&store, &memory, &candidates, &verdicts).unwrap();
	assert_eq!(applied.promoted, 1, "{applied:?}");
	assert!(applied.failed.is_empty(), "{applied:?}");

	let memories = memory.all();
	assert_eq!(memories.len(), 1);
	assert_eq!(memories[0].body, "cargo test takes about 40s");
	assert_eq!(memories[0].source_note.as_deref(), Some(note.id.as_str()));
	// The note is gone from search so a later pass cannot promote it twice.
	assert!(store.search_notes("cargo", 5).unwrap().is_empty());
	assert_eq!(
		store.get_note(&note.id).unwrap().unwrap().superseded_by,
		Some(memories[0].id.clone())
	);
}

#[test]
fn a_note_with_a_subject_scope_is_project_scoped() {
	let store = Store::open_in_memory().unwrap();
	let dir = project();
	let memory = memory_for(&dir);
	let other = project();
	let note = store
		.add_note(None, "gotcha", "bash has no network", "crates/tools/src/sandbox.rs")
		.unwrap();
	let candidates = vec![Candidate {
		note: note.clone(),
		related: vec![],
	}];
	let verdicts = vec![Verdict::Promote {
		note_id: note.id.clone(),
		body: "bash runs without network access".to_string(),
		kind: "gotcha".to_string(),
		merge_into: None,
	}];
	apply(&store, &memory, &candidates, &verdicts).unwrap();

	// Correct in one project, not necessarily in the next: the file lands under
	// this project's `.agents/memory/`, so another directory cannot see it.
	assert_eq!(memory.all().len(), 1);
	assert_eq!(memory_for(&other).all().len(), 0);
}

#[test]
fn merge_updates_the_target_instead_of_adding_a_row() {
	let store = Store::open_in_memory().unwrap();
	let dir = project();
	let memory = memory_for(&dir);
	let existing = memory
		.add("project", "fact", "the port is 8080", "", None)
		.unwrap();
	let note = store.add_note(None, "fact", "the port moved to 9090", "").unwrap();
	let candidates = vec![Candidate {
		note: note.clone(),
		related: vec![existing.clone()],
	}];
	let verdicts = vec![Verdict::Promote {
		note_id: note.id.clone(),
		body: "the port is 9090".to_string(),
		kind: "fact".to_string(),
		merge_into: Some(existing.id.clone()),
	}];

	let applied = apply(&store, &memory, &candidates, &verdicts).unwrap();
	assert_eq!(applied.merged, 1, "{applied:?}");
	let memories = memory.all();
	assert_eq!(memories.len(), 1, "a merge must not leave the old value behind");
	assert_eq!(memories[0].body, "the port is 9090");
	// A merge rewrites the existing file rather than creating a second one.
	assert_eq!(memories[0].path, existing.path);
}

#[test]
fn discard_leaves_the_note_available() {
	let store = Store::open_in_memory().unwrap();
	let dir = project();
	let memory = memory_for(&dir);
	let note = store.add_note(None, "fact", "was debugging the parser", "").unwrap();
	let candidates = vec![Candidate {
		note: note.clone(),
		related: vec![],
	}];
	let verdicts = vec![Verdict::Discard {
		note_id: note.id.clone(),
		reason: "task-local".to_string(),
	}];

	let applied = apply(&store, &memory, &candidates, &verdicts).unwrap();
	assert_eq!(applied.discarded, 1);
	assert_eq!(memory.all().len(), 0);
	// Not deleted: a later pass or a human can still reconsider it.
	assert_eq!(store.search_notes("parser", 5).unwrap().len(), 1);
}

#[test]
fn failures_are_reported_not_swallowed() {
	let store = Store::open_in_memory().unwrap();
	let dir = project();
	let memory = memory_for(&dir);
	let note = store.add_note(None, "fact", "something", "").unwrap();
	let candidates = vec![Candidate {
		note: note.clone(),
		related: vec![],
	}];
	// Merging into a memory that does not exist must not look like success.
	let verdicts = vec![Verdict::Promote {
		note_id: note.id.clone(),
		body: "x".to_string(),
		kind: "fact".to_string(),
		merge_into: Some("missing-memory".to_string()),
	}];
	let applied = apply(&store, &memory, &candidates, &verdicts).unwrap();
	assert_eq!(applied.merged, 0);
	assert_eq!(applied.failed.len(), 1, "{applied:?}");
	assert!(applied.failed[0].contains("no memory"), "{applied:?}");
}

#[test]
fn a_duplicate_promotion_is_reported_and_the_note_is_kept() {
	let store = Store::open_in_memory().unwrap();
	let dir = project();
	let memory = memory_for(&dir);
	// The note has no subject, so the pass promotes it as `global`; seeding a
	// *project* entry with the same body would be a different scope and correctly
	// allowed through.
	memory.add("global", "fact", "same fact", "", None).unwrap();
	let note = store.add_note(None, "fact", "same fact", "").unwrap();
	let candidates = vec![Candidate {
		note: note.clone(),
		related: vec![],
	}];
	let verdicts = vec![Verdict::Promote {
		note_id: note.id.clone(),
		body: "same fact".to_string(),
		kind: "fact".to_string(),
		merge_into: None,
	}];
	let applied = apply(&store, &memory, &candidates, &verdicts).unwrap();
	assert_eq!(applied.promoted, 0);
	assert_eq!(applied.failed.len(), 1, "{applied:?}");
	// Still live, so the model can be asked to merge next time.
	assert_eq!(store.search_notes("same fact", 5).unwrap().len(), 1);
}

#[test]
fn selection_respects_the_settle_window() {
	let store = Store::open_in_memory().unwrap();
	let dir = project();
	let memory = memory_for(&dir);
	store
		.add_note(None, "fact", "written just now", "")
		.unwrap();
	// A cutoff in the past excludes a note written now.
	let cutoff = store.settle_cutoff_iso(12).unwrap();
	assert!(
		select_candidates(&store, &memory, &cutoff, 10).unwrap().is_empty(),
		"a fresh note must not be curated before its session has settled"
	);
	// A cutoff at the start of time includes it, which is what a manual run uses.
	let future = store.settle_cutoff_iso(-1).unwrap();
	assert_eq!(select_candidates(&store, &memory, &future, 10).unwrap().len(), 1);
}

#[test]
fn selection_attaches_related_memory_for_merging() {
	let store = Store::open_in_memory().unwrap();
	let dir = project();
	let memory = memory_for(&dir);
	memory
		.add("project", "fact", "cargo build takes 30s", "", None)
		.unwrap();
	store
		.add_note(None, "fact", "cargo build measured at 30s again", "")
		.unwrap();
	let cutoff = store.settle_cutoff_iso(-1).unwrap();
	let candidates = select_candidates(&store, &memory, &cutoff, 10).unwrap();
	assert_eq!(candidates.len(), 1);
	assert_eq!(candidates[0].related.len(), 1, "{:?}", candidates[0].related);
}

#[test]
fn settlement_cutoff_is_an_iso_timestamp() {
	let store = Store::open_in_memory().unwrap();
	let cutoff = store.settle_cutoff_iso(12).unwrap();
	assert!(cutoff.ends_with('Z'), "{cutoff}");
	assert!(cutoff.len() >= 20, "{cutoff}");
}
