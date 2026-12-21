use super::*;

#[test]
fn an_unterminated_fence_is_treated_as_body_text() {
    // A file that starts with `---` but never closes it is not front matter; the
    // fact must still be injected rather than swallowed into a broken header.
    let parsed = MemoryFile::parse("---\nkind: fact\n\nno closing fence\n").unwrap();
    let memory = parsed.to_memory("global", "", &PathBuf::from("x"));
    assert!(
        memory.body.contains("no closing fence"),
        "{:?}",
        memory.body
    );
}

#[test]
fn a_trailing_partial_handle_resolves() {
    // The handle printed by `/memory` and the tools is the tail of the id, so the
    // lookup must accept a suffix, not only a prefix.
    let dir = project();
    let memory = store_for(&dir);
    let entry = memory
        .add("project", "fact", "resolvable", "", None)
        .unwrap();
    let handle = short_id(&entry.id);
    let found = memory.find(&handle).unwrap().expect("the handle resolves");
    assert_eq!(found.id, entry.id);
}

#[test]
fn an_ambiguous_handle_names_the_candidates() {
    let dir = project();
    let memory = memory_for(&dir);
    // Two entries whose ids share a prefix, written by hand so the collision is
    // certain rather than a property of random UUIDs.
    std::fs::create_dir_all(dir.join("home").join(crate::MEMORY_DIR)).unwrap();
    let project_dir = crate::memory_dir("project", &dir.to_string_lossy()).unwrap();
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::write(
        project_dir.join("a.json"),
        "{\n  \"id\": \"dup-abcdef\",\n  \"kind\": \"fact\"\n}\n\nfirst\n",
    )
    .unwrap();
    std::fs::write(
        project_dir.join("b.json"),
        "{\n  \"id\": \"dup-123456\",\n  \"kind\": \"fact\"\n}\n\nsecond\n",
    )
    .unwrap();

    let error = memory.find("dup-").unwrap_err().to_string();
    assert!(error.contains("ambiguous"), "{error}");
    assert!(error.contains("use more characters"), "{error}");
    // The message names the candidates so the user can tell them apart.
    assert!(
        error.contains("abcdef") || error.contains("123456"),
        "{error}"
    );
}
