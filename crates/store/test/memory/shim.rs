use super::*;

#[test]
fn store_shim_still_reads_the_files() {
    // The `/dream` pass and older call sites only hold a `Store`; the shim keeps
    // them working without threading a second handle through every signature.
    let dir = project();
    store_for(&dir)
        .add("project", "fact", "shim reads this", "", None)
        .unwrap();
    let store = Store::open_in_memory().unwrap();
    // `memories_for` also reads the real `$HOME` for global entries, so count the
    // project scope rather than pinning a total that depends on the machine's
    // `~/.agents/memory/`.
    let project: Vec<_> = store
        .memories_for(&dir.to_string_lossy())
        .unwrap()
        .into_iter()
        .filter(|memory| memory.scope == "project")
        .collect();
    assert_eq!(project.len(), 1);
    assert_eq!(project[0].body, "shim reads this");
}
