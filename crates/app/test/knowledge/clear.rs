use super::*;

#[test]
fn prepare_seeds_the_template_only_once() {
    let dir = project();
    let launch = dir_of(&dir);
    let (first, seeded) = crate::handoff::clear_prepare(&launch).unwrap();
    assert!(seeded, "a project with no handoff gets the template");
    assert!(first.contains("## Goal"), "{first}");

    let (second, seeded_again) = crate::handoff::clear_prepare(&launch).unwrap();
    assert!(!seeded_again, "a second run must not overwrite real content");
    assert_eq!(first, second);
}


#[test]
fn finish_refuses_an_unwritten_handoff_and_keeps_the_session() {
    // This is the guard that a single blind `write_file` cannot give: the file is
    // read back, and an unfilled template means the reset must not happen.
    let dir = project();
    let launch = dir_of(&dir);
    crate::handoff::clear_prepare(&launch).unwrap();
    let error = crate::handoff::clear_finish(&launch, "")
        .unwrap_err()
        .to_string();
    assert!(error.contains("not a usable handoff"), "{error}");
    assert!(error.contains("(fill in)"), "{error}");
}


#[test]
fn finish_appends_the_facts_and_reports_the_size() {
    let dir = project();
    let launch = dir_of(&dir);
    crate::handoff::clear_prepare(&launch).unwrap();
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        text.push_str(&format!("## {section}\n- real content\n\n"));
    }
    handoff::write(&handoff::path_for(&launch), &text).unwrap();

    let history = vec![chat_protocol::ChatMessage {
        role: "assistant".to_string(),
        content: None,
        tool_call_id: None,
        tool_calls: Some(vec![chat_protocol::ToolCall {
            id: "1".to_string(),
            type_field: "function".to_string(),
            function: chat_protocol::FunctionCall {
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo build"}"#.to_string(),
            },
        }]),
    }];
    let outcome = crate::handoff::clear_finish(&launch, &crate::handoff::fact_sections(&history)).unwrap();
    assert!(outcome.facts_appended);
    assert!(outcome.chars > 0);
    let on_disk = handoff::read(&launch);
    assert!(on_disk.contains("cargo build"), "{on_disk}");
}

// ----------------------------------------------------------------- the memory


