use super::*;

/// A store that reads a temp directory as the machine-wide scope.
fn store_with_system(dir: &Path) -> (MemoryStore, PathBuf) {
    let system = dir.join("system");
    std::fs::create_dir_all(&system).unwrap();
    let memory = MemoryStore::with_home(dir.to_string_lossy().to_string(), dir.join("home"))
        .with_system_root(&system);
    (memory, system)
}

#[test]
fn system_entries_are_read_first_and_labelled() {
    // A machine-wide fact applies everywhere, so it comes before the user's own
    // project and global entries. The label has to say where it came from, or the
    // model cannot tell an administrator's policy from something the user said.
    let dir = project();
    let (memory, system) = store_with_system(&dir);
    std::fs::write(
        system.join("policy.md"),
        "---\nid: machine-policy\nkind: policy\n---\n\nUse tabs in generated code.\n",
    )
    .unwrap();
    memory
        .add("project", "fact", "the project fact", "", None)
        .unwrap();

    let entries = memory.all();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].scope, "system");
    assert_eq!(entries[0].body, "Use tabs in generated code.");
    assert_eq!(entries[1].scope, "project");
    let block = render_memory_block(&entries);
    assert!(block.contains("[system:policy]"), "{block}");
    assert!(block.contains("[fact] the project fact"), "{block}");
}

#[test]
fn system_memory_cannot_be_added_edited_or_removed() {
    // The files live under `/etc`, so a model turn must not be able to change them
    // even by asking for the scope explicitly.
    let dir = project();
    let (memory, system) = store_with_system(&dir);
    std::fs::write(
        system.join("policy.md"),
        "---\nid: machine-policy\nkind: policy\n---\n\nUse tabs.\n",
    )
    .unwrap();

    let added = memory.add("system", "fact", "a new machine fact", "", None);
    assert!(added.is_err(), "system add must fail");
    assert!(format!("{:#}", added.unwrap_err()).contains("read-only"));

    let edited = memory.update("machine-policy", "changed", None);
    assert!(edited.is_err(), "system update must fail");

    let removed = memory.remove("machine-policy");
    assert!(removed.is_err(), "system removal must fail");
    assert!(
        system.join("policy.md").exists(),
        "the file must be untouched"
    );
}

#[test]
fn a_missing_system_directory_is_no_memory() {
    // Most machines have no system knowledge. That must be an empty set, not an
    // error and not a reason to skip the project's own entries.
    let dir = project();
    let memory = MemoryStore::with_home(dir.to_string_lossy().to_string(), dir.join("home"))
        .with_system_root(dir.join("absent"));
    memory
        .add("project", "fact", "still here", "", None)
        .unwrap();

    let entries = memory.all();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].scope, "project");
}
