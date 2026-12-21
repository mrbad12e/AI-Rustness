use super::*;

#[test]
fn a_written_file_is_markdown_with_front_matter() {
    // The file is a document, not a JSON blob: front matter, then the fact. This is
    // the format `/dream` and `memory_add` produce, so it is what a user opens.
    let dir = project();
    let memory = store_for(&dir);
    let entry = memory
        .add("project", "gotcha", "uses bwrap for bash", "", None)
        .unwrap();
    let text = std::fs::read_to_string(&entry.path).unwrap();

    assert!(text.starts_with("---\n"), "{text}");
    assert!(text.contains("id: "), "{text}");
    assert!(text.contains("kind: gotcha"), "{text}");
    // The body follows the closing fence, separated by a blank line.
    let body = text.split_once("\n---\n").expect("closing fence").1;
    assert_eq!(body.trim(), "uses bwrap for bash");
    assert!(!text.contains('{'), "no JSON in the written form: {text}");
}

#[test]
fn front_matter_round_trips_through_parse() {
    // Every field the renderer/injector depends on must survive a write+read, or an
    // edit silently demotes the entry to a default fact.
    let dir = project();
    let memory = store_for(&dir);
    let entry = memory
        .add(
            "project",
            "decision",
            "body text",
            "crates/store",
            Some("note-7"),
        )
        .unwrap();
    let parsed = MemoryFile::parse(&std::fs::read_to_string(&entry.path).unwrap()).unwrap();
    let again = parsed.to_memory(
        "project",
        &dir.to_string_lossy(),
        &PathBuf::from(&entry.path),
    );
    assert_eq!(again.id, entry.id);
    assert_eq!(again.kind, "decision");
    assert_eq!(again.body, "body text");
    assert_eq!(again.subject, "crates/store");
    assert_eq!(again.source_note.as_deref(), Some("note-7"));
    assert_eq!(again.created_at, entry.created_at);
}

#[test]
fn a_value_that_looks_like_another_type_stays_a_string() {
    // YAML would otherwise read `123` as a number and `true` as a bool, and the
    // timestamp/quoting logic is exactly where that bites.
    let mut memory = Memory {
        id: "12345".to_string(),
        scope: "global".to_string(),
        project: String::new(),
        kind: "true".to_string(),
        body: "a fact".to_string(),
        subject: "yes".to_string(),
        summary: String::new(),
        merged_from: Vec::new(),
        source_note: None,
        created_at: "2026-12-04T09:31:07.447Z".to_string(),
        updated_at: String::new(),
        path: String::new(),
    };
    memory.updated_at = memory.created_at.clone();
    let text = MemoryFile::from_memory(&memory).write();
    let parsed = MemoryFile::parse(&text)
        .unwrap()
        .to_memory("global", "", &PathBuf::from("x"));
    assert_eq!(parsed.id, "12345");
    assert_eq!(parsed.kind, "true");
    assert_eq!(parsed.subject, "yes");
    assert_eq!(parsed.created_at, "2026-12-04T09:31:07.447Z");
}

#[test]
fn a_newline_in_a_header_value_cannot_break_the_fence() {
    // A subject taken from a note could contain a newline; it must not be able to
    // inject a line that closes the front matter early.
    let memory = Memory {
        id: "n1".to_string(),
        scope: "global".to_string(),
        project: String::new(),
        kind: "fact".to_string(),
        body: "the body".to_string(),
        subject: "line one\n---\nline two".to_string(),
        summary: String::new(),
        merged_from: Vec::new(),
        source_note: None,
        created_at: "2026-01-01T00:00:00.000Z".to_string(),
        updated_at: "2026-01-01T00:00:00.000Z".to_string(),
        path: String::new(),
    };
    let text = MemoryFile::from_memory(&memory).write();
    let parsed = MemoryFile::parse(&text)
        .unwrap()
        .to_memory("global", "", &PathBuf::from("x"));
    // The body is still the body, so the fence was not closed by the subject.
    assert_eq!(parsed.body, "the body");
    assert!(!parsed.subject.contains('\n'), "{:?}", parsed.subject);
}
