use super::*;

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
        select_candidates(&store, &memory, &cutoff, 10)
            .unwrap()
            .is_empty(),
        "a fresh note must not be curated before its session has settled"
    );
    // A cutoff at the start of time includes it, which is what a manual run uses.
    let future = store.settle_cutoff_iso(-1).unwrap();
    assert_eq!(
        select_candidates(&store, &memory, &future, 10)
            .unwrap()
            .len(),
        1
    );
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
    assert_eq!(
        candidates[0].related.len(),
        1,
        "{:?}",
        candidates[0].related
    );
}

#[test]
fn settlement_cutoff_is_an_iso_timestamp() {
    let store = Store::open_in_memory().unwrap();
    let cutoff = store.settle_cutoff_iso(12).unwrap();
    assert!(cutoff.ends_with('Z'), "{cutoff}");
    assert!(cutoff.len() >= 20, "{cutoff}");
}
