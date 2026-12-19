use super::*;

#[test]
fn update_rewrites_the_same_file_instead_of_adding_a_contradiction() {
    let dir = project();
    let memory = store_for(&dir);
    let entry = memory
        .add("project", "fact", "port is 8080", "", None)
        .unwrap();
    let path = entry.path.clone();
    memory.update(&entry.id, "port is 9090", None).unwrap();

    let all = memory.all();
    assert_eq!(
        all.len(),
        1,
        "an update must not leave the old value behind"
    );
    assert_eq!(all[0].body, "port is 9090");
    // The file is the same one, so the entry keeps its place in history.
    assert_eq!(all[0].path, path);
    assert_eq!(all[0].id, entry.id);
    // A correction never looks older than the entry it corrects. (Whether the
    // stamp actually moves depends on the clock, so the "always moves" invariant is
    // pinned deterministically by `timestamps_never_go_backwards`.)
    assert!(all[0].updated_at >= all[0].created_at, "{:?}", all[0]);
}

#[test]
fn update_preserves_header_keys_this_version_does_not_know() {
    // The user owns the file: an edit through the tool must not drop `"ticket"`.
    let dir = project();
    let memory = store_for(&dir);
    let entry = memory.add("project", "fact", "original", "", None).unwrap();
    let mut file = MemoryFile::parse(&std::fs::read_to_string(&entry.path).unwrap()).unwrap();
    let mut text = file.write();
    // A key this version does not own, added to the front matter by hand.
    text = text.replace("kind:", "ticket: ABC-1\nkind:");
    std::fs::write(&entry.path, &text).unwrap();
    file = MemoryFile::parse(&text).unwrap();
    assert_eq!(file.write().contains("ABC-1"), true);

    memory.update(&entry.id, "corrected", None).unwrap();
    let after = std::fs::read_to_string(&entry.path).unwrap();
    assert!(after.contains("ABC-1"), "{after}");
    assert!(after.contains("corrected"), "{after}");
}

#[test]
fn update_and_remove_report_a_missing_id() {
    let dir = project();
    let memory = store_for(&dir);
    let error = memory.update("nope", "x", None).unwrap_err().to_string();
    assert!(error.contains("no memory"), "{error}");
    let error = memory.remove("nope").unwrap_err().to_string();
    assert!(error.contains("no memory"), "{error}");
}

#[test]
fn remove_deletes_the_file() {
    let dir = project();
    let memory = store_for(&dir);
    let entry = memory
        .add("project", "fact", "removable", "", None)
        .unwrap();
    memory.remove(&entry.id).unwrap();
    assert!(memory.all().is_empty());
    assert!(
        !std::path::Path::new(&entry.path).exists(),
        "{}",
        entry.path
    );
}
