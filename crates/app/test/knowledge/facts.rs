use super::*;

#[test]
fn the_fact_sections_come_from_observed_tool_calls() {
    // These are the harness's contribution and cannot be hallucinated: a path is
    // here because a tool opened it, a command because a shell ran it.
    let history = vec![
        chat_protocol::ChatMessage::from_response(
            chat_protocol::Role::ASSISTANT,
            None,
            vec![chat_protocol::ToolCall::function(
                "1",
                "read_file",
                r#"{"path":"crates/store/src/lib.rs"}"#,
            )],
        ),
        chat_protocol::ChatMessage::from_response(
            chat_protocol::Role::ASSISTANT,
            None,
            vec![chat_protocol::ToolCall::function(
                "2",
                "bash",
                r#"{"command":"cargo test -p store"}"#,
            )],
        ),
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
    let history = vec![chat_protocol::ChatMessage::new(
        chat_protocol::Role::USER,
        "hello",
    )];
    assert!(handoff::fact_sections(&history).trim().is_empty());
}

#[test]
fn merging_facts_replaces_a_stale_section_instead_of_duplicating_it() {
    // A second `/clear` in the same project must not leave two `Files touched`
    // sections behind, which would still pass the checker.
    let text =
        format!("# HANDOFF\n\n## Objective\n- ship it\n\n## Files touched\n- an-old-file.rs\n");
    let merged = crate::handoff::merge_facts(&text, "## Files touched\n- a-new-file.rs");
    assert_eq!(merged.matches("## Files touched").count(), 1, "{merged}");
    assert!(merged.contains("a-new-file.rs"), "{merged}");
    assert!(!merged.contains("an-old-file.rs"), "{merged}");
    assert!(merged.contains("## Objective"), "{merged}");
}

#[test]
fn the_clear_prompt_asks_for_edits_not_a_document() {
    // The whole safety property is that the file is edited under approval; a model
    // that answers with Markdown in the reply has defeated it.
    let prompt = crate::handoff::clear_prompt("", true);
    assert!(prompt.contains("str_replace"), "{prompt}");
    assert!(prompt.contains("Do not rewrite the whole file"), "{prompt}");
    assert!(
        prompt.contains("do not reply with the document"),
        "{prompt}"
    );
    assert!(prompt.contains("Files touched"), "{prompt}");
    assert!(prompt.contains("Observed files"), "{prompt}");
    assert!(prompt.contains("Observed commands"), "{prompt}");
    assert!(prompt.contains("## Objective"), "{prompt}");
    assert!(prompt.contains("### Completed"), "{prompt}");
}
