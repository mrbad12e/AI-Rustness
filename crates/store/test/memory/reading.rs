use super::*;

#[test]
fn a_hand_written_markdown_file_is_read_as_a_fact() {
    // The point of files: the user can drop one in without knowing the format.
    let dir = project();
    let memory_dir = crate::memory_dir("project", &dir.to_string_lossy()).unwrap();
    std::fs::create_dir_all(&memory_dir).unwrap();
    std::fs::write(
        memory_dir.join("notes.json"),
        "Never run the release script by hand.\n",
    )
    .unwrap();

    let all = store_for(&dir).all();
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].kind, "fact");
    assert_eq!(all[0].body, "Never run the release script by hand.");
    // No header means no id, so one is derived from the body and is stable.
    assert_eq!(all[0].id.len(), 16, "{}", all[0].id);
    assert_eq!(store_for(&dir).all()[0].id, all[0].id);
}

#[test]
fn a_dot_md_file_is_read_like_a_dot_json_one() {
    // Regression: the module promised a hand-written Markdown file would be read,
    // but only `.json` was discovered, so `memory/notes.md` was silently ignored.
    // `.md` is the name a user reaches for when writing prose by hand.
    let dir = project();
    let memory_dir = crate::memory_dir("project", &dir.to_string_lossy()).unwrap();
    std::fs::create_dir_all(&memory_dir).unwrap();
    std::fs::write(
        memory_dir.join("build-step.md"),
        "# Build\n\nUse `cargo test -p store` for the fast loop.\n",
    )
    .unwrap();

    let all = store_for(&dir).all();
    assert_eq!(all.len(), 1, "{all:?}");
    assert!(
        all[0].body.contains("cargo test -p store"),
        "{:?}",
        all[0].body
    );
    assert_eq!(all[0].kind, "fact");
    // The path is what `/memory` prints, so it must name the file that was found.
    assert!(all[0].path.ends_with("build-step.md"), "{}", all[0].path);
}

#[test]
fn a_dot_md_file_with_a_header_keeps_its_fields() {
    // The extension is only a hint: a `.md` file may still carry the JSON header,
    // which is how a `.json` entry looks after a user renames it.
    let dir = project();
    let memory_dir = crate::memory_dir("project", &dir.to_string_lossy()).unwrap();
    std::fs::create_dir_all(&memory_dir).unwrap();
    std::fs::write(
		memory_dir.join("headed.md"),
		"{\n  \"id\": \"headed-1\",\n  \"kind\": \"gotcha\",\n  \"subject\": \"crates/store\"\n}\n\n\
		 Tabs, not spaces, in the store crate.\n",
	)
	.unwrap();

    let all = store_for(&dir).all();
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].id, "headed-1");
    assert_eq!(all[0].kind, "gotcha");
    assert_eq!(all[0].subject, "crates/store");
    assert_eq!(all[0].body, "Tabs, not spaces, in the store crate.");
}

#[test]
fn files_that_are_not_memory_are_ignored() {
    // Only the exact `json`/`md` extensions are read, so an editor backup or a
    // scratch note in the directory cannot inject itself into the prompt.
    let dir = project();
    let memory_dir = crate::memory_dir("project", &dir.to_string_lossy()).unwrap();
    std::fs::create_dir_all(&memory_dir).unwrap();
    for name in [
        "notes.md.bak",
        "scratch.txt",
        "notes.markdown",
        "draft.md.tmp",
    ] {
        std::fs::write(memory_dir.join(name), "not a memory\n").unwrap();
    }
    std::fs::write(memory_dir.join("real.md"), "a real fact\n").unwrap();

    let (memories, unreadable) = store_for(&dir).all_reported();
    assert_eq!(memories.len(), 1, "{memories:?}");
    assert_eq!(memories[0].body, "a real fact");
    assert!(unreadable.is_empty(), "{unreadable:?}");
}

#[test]
fn a_file_keeps_its_body_verbatim_including_blank_lines() {
    let dir = project();
    let memory = store_for(&dir);
    let body = "First line.\n\nSecond paragraph with a | pipe and \"quotes\".";
    memory.add("project", "fact", body, "", None).unwrap();
    assert_eq!(memory.all()[0].body, body);
}

#[test]
fn a_broken_file_is_reported_not_silently_dropped() {
    let dir = project();
    let memory_dir = crate::memory_dir("project", &dir.to_string_lossy()).unwrap();
    std::fs::create_dir_all(&memory_dir).unwrap();
    std::fs::write(memory_dir.join("bad.json"), "{ not json at all\n").unwrap();
    store_for(&dir)
        .add("project", "fact", "good one", "", None)
        .unwrap();

    let (memories, unreadable) = store_for(&dir).all_reported();
    assert_eq!(memories.len(), 1, "the good file still loads");
    assert_eq!(unreadable.len(), 1, "{unreadable:?}");
    assert!(unreadable[0].contains("bad.json"), "{unreadable:?}");
}
