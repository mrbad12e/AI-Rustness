use super::*;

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
