use super::*;

#[test]
fn prompt_numbers_notes_and_shows_related_memory() {
    let prompt = build_prompt(&candidates());
    assert!(prompt.contains("[1]"), "{prompt}");
    assert!(prompt.contains("[3]"), "{prompt}");
    assert!(prompt.contains("cargo test takes 40s"), "{prompt}");
    // Without the existing memory the model cannot choose MERGE over a duplicate.
    let with_related = build_prompt(&[candidate(
        "n1",
        "",
        "cargo test takes 40s",
        vec![Memory {
            id: "m1".to_string(),
            scope: "global".to_string(),
            project: String::new(),
            kind: "fact".to_string(),
            body: "cargo test takes 40 seconds".to_string(),
            subject: String::new(),
            summary: String::new(),
            merged_from: Vec::new(),
            source_note: None,
            created_at: String::new(),
            updated_at: String::new(),
            path: String::new(),
        }],
    )]);
    assert!(with_related.contains("related memory"), "{with_related}");
    assert!(with_related.contains("m1"), "{with_related}");
}
