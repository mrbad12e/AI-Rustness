use super::*;

#[test]
fn move_between_scopes_is_decided_by_the_directory_not_the_header() {
    // Copying a file between the two directories changes its scope, so a stale
    // `"scope"` in the header cannot make a global entry look project-local.
    let dir = project();
    let home = dir.join("home");
    let memory = MemoryStore::with_home(dir.to_string_lossy().to_string(), &home);
    let entry = memory.add("project", "fact", "moves", "", None).unwrap();
    let global_dir = home.join(crate::MEMORY_DIR);
    std::fs::create_dir_all(&global_dir).unwrap();
    let target = global_dir.join("moved-test-entry.json");
    std::fs::copy(&entry.path, &target).unwrap();

    let globals = MemoryStore::with_home("", &home).all();
    let moved = globals
        .iter()
        .find(|candidate| candidate.body == "moves")
        .expect("the copied entry is global");
    assert_eq!(moved.scope, "global");
    assert_eq!(moved.project, "");
    let _ = std::fs::remove_file(&target);
}

#[test]
fn timestamps_never_go_backwards() {
    // Two writes inside one millisecond must not produce an identical or earlier
    // `updated_at`, or a later history build cannot tell a correction happened.
    // Feeding the same instant twice forces the collision the wall clock usually
    // hides (and sometimes hides from a test that races two real writes).
    use std::time::{Duration, UNIX_EPOCH};
    let same = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
    let first = crate::memory::next_iso(same);
    let second = crate::memory::next_iso(same);
    assert!(second > first, "{second} must sort after {first}");
    assert!(
        first.ends_with('Z') && second.ends_with('Z'),
        "{first} {second}"
    );
    assert_eq!(first.len(), second.len(), "{first} {second}");
}
