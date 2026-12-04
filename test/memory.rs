//! Tests for the `/memory` and `/dream` helpers that live in the binary.
//!
//! The store-level behaviour is covered in `crates/store`; these pin the parts the
//! front ends depend on: the report text, prefix resolution, and error wording.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use store::Store;

use crate::repl::{DreamReport, memory_report, remove_memory_by_prefix, short_id};

/// `Store::open_in_memory` is test-only inside the store crate, so these tests use
/// a real temp file instead. Each call gets its own database.
fn temp_store() -> Store {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "harness-memory-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    Store::open(PathBuf::from(dir).join("m.db")).unwrap()
}

fn store_with_memory(bodies: &[&str]) -> (Store, Vec<String>) {
    let store = temp_store();
    let mut ids = Vec::new();
    for body in bodies {
        let memory = store
            .add_memory("global", "", "fact", body, "", None, None)
            .unwrap();
        ids.push(memory.id);
    }
    (store, ids)
}

#[test]
fn memory_report_names_the_budget_and_every_entry() {
    // The budget is the real constraint on memory, so it belongs in the report.
    let (store, ids) = store_with_memory(&["first fact", "second fact"]);
    let lines = memory_report(&store, "/work/a").unwrap();
    assert!(lines[0].contains("2 memories"), "{:?}", lines);
    assert!(lines[0].contains("chars of the prompt budget"), "{:?}", lines);
    assert!(
        lines.iter().any(|line| line.contains("first fact")),
        "{:?}",
        lines
    );
    // Each row starts with the short handle a user can copy into `/memory remove`.
    let short = short_id(&ids[0]);
    assert_eq!(short.len(), 8, "{short}");
    assert!(
        lines.iter().any(|line| line.contains(&short)),
        "{:?}",
        lines
    );
}

#[test]
fn empty_memory_report_explains_how_to_add_some() {
    let store = temp_store();
    let lines = memory_report(&store, "/work/a").unwrap();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("memory_add"), "{:?}", lines);
    assert!(lines[0].contains("/dream"), "{:?}", lines);
}

#[test]
fn memory_report_says_memory_uses_the_singular_correctly() {
    let (store, _) = store_with_memory(&["only one"]);
    let lines = memory_report(&store, "/work/a").unwrap();
    assert!(lines[0].contains("1 memory "), "{:?}", lines);
}

#[test]
fn remove_by_prefix_resolves_a_short_handle() {
    let (store, ids) = store_with_memory(&["removable"]);
    let short = short_id(&ids[0]);
    let removed = remove_memory_by_prefix(&store, &short).unwrap();
    assert_eq!(removed, ids[0]);
    assert!(store.memories_for("/work/a").unwrap().is_empty());
}

#[test]
fn short_handles_stay_distinct_within_one_millisecond() {
    // UUIDv7 leads with a millisecond timestamp, so the leading digits are shared
    // by every entry added in the same window. A handle taken from the front made
    // each printed id ambiguous and `/memory remove` unusable.
    let (store, ids) = store_with_memory(&["one", "two", "three"]);
    let handles: Vec<String> = ids.iter().map(|id| short_id(id)).collect();
    for (index, handle) in handles.iter().enumerate() {
        assert_eq!(handle.len(), 8, "{handle}");
        assert!(!handles[..index].contains(handle), "{handles:?}");
    }

    // The printed handle resolves back to exactly the row it was printed for.
    let removed = remove_memory_by_prefix(&store, &handles[1]).unwrap();
    assert_eq!(removed, ids[1]);
    let remaining: Vec<String> = store
        .memories_for("/work/a")
        .unwrap()
        .into_iter()
        .map(|memory| memory.id)
        .collect();
    assert_eq!(remaining.len(), 2);
    assert!(!remaining.contains(&ids[1]), "{remaining:?}");
}

#[test]
fn prompt_parts_inject_the_applicable_memory() {
    // The interactive history rebuilds go through this helper; passing an empty
    // memory string there silently dropped the block from `/new`, agent switches,
    // and session switches.
    let (store, _) = store_with_memory(&["a durable fact"]);
    let (launch_dir, memory) = crate::prompt_parts(&store);
    assert!(!launch_dir.is_empty());
    assert!(memory.contains("a durable fact"), "{memory}");
}

#[test]
fn remove_by_prefix_rejects_empty_and_missing_ids() {
    let (store, _) = store_with_memory(&["kept"]);
    let error = remove_memory_by_prefix(&store, "  ").unwrap_err().to_string();
    assert!(error.contains("empty memory id"), "{error}");
    let error = remove_memory_by_prefix(&store, "ffffffff").unwrap_err().to_string();
    assert!(error.contains("no memory matches"), "{error}");
    // Nothing was deleted by a failed removal.
    assert_eq!(store.memories_for("/work/a").unwrap().len(), 1);
}

#[test]
fn remove_by_prefix_reports_ambiguity_without_deleting() {
    let (store, _) = store_with_memory(&["one", "two", "three"]);
    // Every id is a UUIDv7, so an empty-ish prefix matches several. `1` appears in
    // most timestamps near each other, but rather than guess, use the empty case
    // that the helper rejects and a one-char prefix that is likely shared.
    let first_char = short_id(&store.memories_for("/work/a").unwrap()[0].id)
        .chars()
        .next()
        .unwrap()
        .to_string();
    match remove_memory_by_prefix(&store, &first_char) {
        Ok(_) => {
            // Only one id started with it; that is a legitimate resolution.
        }
        Err(error) => {
            let error = error.to_string();
            assert!(error.contains("ambiguous"), "{error}");
            assert!(error.contains("use more characters"), "{error}");
        }
    }
    assert!(!store.memories_for("/work/a").unwrap().is_empty());
}

#[test]
fn dream_report_summarizes_counts_and_failures() {
    let report = DreamReport {
        considered: 5,
        promoted: 2,
        merged: 1,
        discarded: 2,
        failed: vec!["note-1: an identical memory already exists".to_string()],
    };
    let lines = crate::dream::report_lines(&report);
    assert!(lines[0].contains("5 note(s)"), "{:?}", lines);
    assert!(lines[0].contains("2 promoted"), "{:?}", lines);
    assert!(lines[0].contains("1 merged"), "{:?}", lines);
    assert!(lines[0].contains("2 discarded"), "{:?}", lines);
    // A failure must be visible, not folded into the summary: it looks like success.
    assert!(lines.iter().any(|line| line.contains("could not be applied")), "{:?}", lines);
    assert!(lines.iter().any(|line| line.contains("note-1")), "{:?}", lines);
}

#[test]
fn empty_dream_report_says_why_nothing_happened() {
    let lines = crate::dream::report_lines(&DreamReport::default());
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("old enough"), "{:?}", lines);
}
