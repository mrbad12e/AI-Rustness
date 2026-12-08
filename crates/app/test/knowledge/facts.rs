use super::*;

#[test]
fn the_fact_sections_come_from_observed_tool_calls() {
    // These are the harness's contribution and cannot be hallucinated: a path is
    // here because a tool opened it, a command because a shell ran it.
    let history = vec![
        chat_protocol::ChatMessage {
            role: "assistant".to_string(),
            content: None,
            tool_call_id: None,
            tool_calls: Some(vec![chat_protocol::ToolCall {
                id: "1".to_string(),
                type_field: "function".to_string(),
                function: chat_protocol::FunctionCall {
                    name: "read_file".to_string(),
                    arguments: r#"{"path":"crates/store/src/lib.rs"}"#.to_string(),
                },
            }]),
        },
        chat_protocol::ChatMessage {
            role: "assistant".to_string(),
            content: None,
            tool_call_id: None,
            tool_calls: Some(vec![chat_protocol::ToolCall {
                id: "2".to_string(),
                type_field: "function".to_string(),
                function: chat_protocol::FunctionCall {
                    name: "bash".to_string(),
                    arguments: r#"{"command":"cargo test -p store"}"#.to_string(),
                },
            }]),
        },
    ];
    let facts = handoff::fact_sections(&history);
    assert!(facts.contains("## Files touched"), "{facts}");
    assert!(facts.contains("crates/store/src/lib.rs"), "{facts}");
    assert!(facts.contains("## Commands that work"), "{facts}");
    assert!(facts.contains("cargo test -p store"), "{facts}");
}


#[test]
fn a_session_that_ran_no_tools_has_no_fact_sections() {
    // An empty `## Files touched` heading would be a section the checker then has
    // to special-case; omitting it is the honest form.
    let history = vec![chat_protocol::ChatMessage {
        role: "user".to_string(),
        content: Some("hello".to_string()),
        tool_call_id: None,
        tool_calls: None,
    }];
    assert!(handoff::fact_sections(&history).trim().is_empty());
}


#[test]
fn merging_facts_replaces_a_stale_section_instead_of_duplicating_it() {
    // A second `/clear` in the same project must not leave two `Files touched`
    // sections behind, which would still pass the checker.
    let text = format!(
        "# HANDOFF\n\n## Goal\n- ship it\n\n## Files touched\n- an-old-file.rs\n"
    );
    let merged = crate::handoff::merge_facts(&text, "## Files touched\n- a-new-file.rs");
    assert_eq!(merged.matches("## Files touched").count(), 1, "{merged}");
    assert!(merged.contains("a-new-file.rs"), "{merged}");
    assert!(!merged.contains("an-old-file.rs"), "{merged}");
    assert!(merged.contains("## Goal"), "{merged}");
}


#[test]
fn the_clear_prompt_asks_for_edits_not_a_document() {
    // The whole safety property is that the file is edited under approval; a model
    // that answers with Markdown in the reply has defeated it.
    let prompt = crate::handoff::clear_prompt("", true);
    assert!(prompt.contains("str_replace"), "{prompt}");
    assert!(prompt.contains("Do not rewrite the whole file"), "{prompt}");
    assert!(prompt.contains("do not reply with the document"), "{prompt}");
    assert!(prompt.contains("Files touched"), "{prompt}");
}


