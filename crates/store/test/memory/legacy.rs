use super::*;

#[test]
fn an_old_json_header_file_is_still_read() {
    // Files written before the front-matter change must keep working: no migration
    // is forced on a directory the user owns.
    let dir = project();
    let memory_dir = crate::memory_dir("project", &dir.to_string_lossy()).unwrap();
    std::fs::create_dir_all(&memory_dir).unwrap();
    std::fs::write(
		memory_dir.join("legacy.json"),
		"{\n  \"id\": \"legacy-1\",\n  \"kind\": \"gotcha\",\n  \"subject\": \"crates/store\"\n}\n\n\
		 tabs, not spaces\n",
	)
	.unwrap();

    let all = store_for(&dir).all();
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].id, "legacy-1");
    assert_eq!(all[0].kind, "gotcha");
    assert_eq!(all[0].body, "tabs, not spaces");
}

#[test]
fn updating_an_old_json_file_rewrites_it_as_markdown() {
    // An edit is where the format converges: the entry keeps its file and history,
    // and the next write is in the current format.
    let dir = project();
    let memory_dir = crate::memory_dir("project", &dir.to_string_lossy()).unwrap();
    std::fs::create_dir_all(&memory_dir).unwrap();
    let path = memory_dir.join("legacy.json");
    std::fs::write(
        &path,
        "{\n  \"id\": \"legacy-2\",\n  \"kind\": \"fact\"\n}\n\nold body\n",
    )
    .unwrap();

    let memory = store_for(&dir);
    memory.update("legacy-2", "new body", None).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("---\n"), "{text}");
    assert!(text.contains("new body"), "{text}");
    assert!(
        !text.contains("{\n  \"id\""),
        "rewritten as front matter: {text}"
    );
}
