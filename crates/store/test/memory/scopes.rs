use super::*;

#[test]
fn memory_round_trips_and_scopes() {
    let dir = project();
    let memory = store_for(&dir);
    memory
        .add("project", "gotcha", "uses bwrap", "", None)
        .unwrap();

    // Scoped memories only apply in their own project directory.
    let other = project();
    assert_eq!(store_for(&other).all().len(), 0);
    assert_eq!(memory.all().len(), 1);

    // Project entries land under the project, never under $HOME.
    let path = PathBuf::from(&memory.all()[0].path);
    assert!(
        path.starts_with(&dir),
        "{} should live under {}",
        path.display(),
        dir.display()
    );
    assert_eq!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .split('.')
            .next_back(),
        Some("md")
    );
}

#[test]
fn project_scope_requires_a_directory() {
    let error = MemoryStore::new("")
        .add("project", "fact", "x", "", None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("project directory"), "{error}");
}

#[test]
fn unknown_scope_is_rejected() {
    let dir = project();
    let error = store_for(&dir)
        .add("universe", "fact", "x", "", None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown memory scope"), "{error}");
}

#[test]
fn duplicate_bodies_are_rejected_in_the_same_scope_only() {
    // The injection cannot afford to repeat itself, so an identical body is
    // refused. The same text in another scope is a different fact.
    let dir = project();
    let memory = store_for(&dir);
    memory
        .add("project", "fact", "same text", "", None)
        .unwrap();
    let error = memory
        .add("project", "fact", "same text", "", None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("identical"), "{error}");
    // A global entry with the same body is a separate scope, so it is allowed.
    memory
        .add("global", "fact", "same text", "", None)
        .expect("a different scope is a different memory");
}
