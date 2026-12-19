use super::*;

#[test]
fn retiring_moves_the_file_into_trash_and_stops_injecting_it() {
    // `.agents/` is git-ignored, so a delete would be unrecoverable. The entry must
    // disappear from the prompt while its text stays on disk.
    let dir = project();
    let memory = memory_for(&dir);
    let entry = memory
        .add("project", "fact", "a retired fact", "somewhere", None)
        .unwrap();
    assert!(store::render_memory_block(&memory.all()).contains("a retired fact"));

    memory
        .retire(&store::short_id(&entry.id), "no longer true")
        .unwrap();
    let block = store::render_memory_block(&memory.all());
    assert!(!block.contains("a retired fact"), "{block}");

    let trash = dir.join(".agents").join("memory").join(".trash");
    let kept: Vec<_> = std::fs::read_dir(&trash)
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "md"))
        .collect();
    assert_eq!(kept.len(), 1, "the retired entry must stay recoverable");
    let text = std::fs::read_to_string(kept[0].path()).unwrap();
    assert!(text.contains("a retired fact"), "{text}");
}

#[test]
fn a_merge_records_the_absorbed_ids_in_the_surviving_file() {
    // The audit trail outlives the retired files, which matters precisely because
    // there is no git history to fall back on.
    let dir = project();
    let memory = memory_for(&dir);
    let first = memory.add("project", "fact", "one", "", None).unwrap();
    let second = memory.add("project", "fact", "two", "", None).unwrap();
    let edit = store::EntryEdit {
        body: "one and two are the same fact".to_string(),
        kind: Some("fact".to_string()),
        summary: Some("the merged fact".to_string()),
        subject: Some("crates/store".to_string()),
        merged_from: vec![second.id.clone()],
    };
    let merged = memory.update_full(&first.id, &edit).unwrap();
    assert_eq!(merged.merged_from, vec![second.id.clone()]);
    assert!(merged.body.contains("the same fact"));
    let text = std::fs::read_to_string(&merged.path).unwrap();
    assert!(text.contains(&second.id), "{text}");
    // The summary is in the prompt; the merged body is not.
    let block = store::render_memory_block(&memory.all());
    assert!(block.contains("the merged fact"), "{block}");
    assert!(!block.contains("one and two are"), "{block}");
}
