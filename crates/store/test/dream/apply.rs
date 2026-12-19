use super::*;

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
        .add_note(
            None,
            "gotcha",
            "bash has no network",
            "crates/tools/src/sandbox.rs",
        )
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
    let note = store
        .add_note(None, "fact", "the port moved to 9090", "")
        .unwrap();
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
    assert_eq!(
        memories.len(),
        1,
        "a merge must not leave the old value behind"
    );
    assert_eq!(memories[0].body, "the port is 9090");
    // A merge rewrites the existing file rather than creating a second one.
    assert_eq!(memories[0].path, existing.path);
}

#[test]
fn discard_leaves_the_note_available() {
    let store = Store::open_in_memory().unwrap();
    let dir = project();
    let memory = memory_for(&dir);
    let note = store
        .add_note(None, "fact", "was debugging the parser", "")
        .unwrap();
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
