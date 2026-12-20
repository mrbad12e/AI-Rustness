//! Unit tests for `context`.

use super::*;
use chat_protocol::{ChatMessage, Role, ToolCall};

fn message(role: &str, content: &str) -> ChatMessage {
    ChatMessage::new(Role::from(role), content)
}

fn tool_result(call_id: &str) -> ChatMessage {
    ChatMessage::tool_result(call_id, "[tool result: read_file]\nok")
}

fn conversation() -> Vec<ChatMessage> {
    vec![
        message("system", "You are a test."),
        message("user", "first question"),
        message("assistant", "first answer"),
        message("user", "second question"),
        message("assistant", "second answer"),
        message("user", "third question"),
        message("assistant", "third answer"),
        message("user", "fourth question"),
        message("assistant", "fourth answer"),
    ]
}

#[test]
fn split_starts_at_a_user_turn_and_keeps_the_tail() {
    let history = conversation();
    let split = split_index(&history, 3).unwrap();
    assert_eq!(history[split].role, Role::USER);
    assert_eq!(history[split].content.as_deref(), Some("third question"));
    assert_eq!(history.len() - split, 4); // one whole turn at least
}

#[test]
fn split_never_separates_a_tool_result_from_its_call() {
    let mut history = conversation();
    history.push(message("assistant", ""));
    history.push(tool_result("c1"));
    history.push(message("user", "after the tool"));
    history.push(message("assistant", "final answer"));

    // The cut lands inside the tool round, so the split walks back to the user
    // message that opened it instead of orphaning the tool result.
    let split = split_index(&history, 3).unwrap();
    assert_eq!(history[split].role, Role::USER);
    assert_eq!(history[split].content.as_deref(), Some("fourth question"));
}

#[test]
fn short_or_uncompactable_history_is_left_alone() {
    let history = vec![
        message("system", "sys"),
        message("user", "hello"),
        message("assistant", "hi"),
    ];
    assert_eq!(split_index(&history, DEFAULT_KEEP_RECENT), None);
    assert!(plan(&history, DEFAULT_KEEP_RECENT).is_none());
}

#[test]
fn summary_input_is_one_string_with_instructions_and_transcript() {
    let input = summary_input(None, &conversation());
    assert!(input.starts_with(SUMMARY_SYSTEM_PROMPT));
    assert!(input.contains("Conversation transcript to summarize:"));
    assert!(input.contains("USER: first question"));
    assert!(input.contains("ASSISTANT: fourth answer"));
    // The standing system prompt is not conversation: summarizing it wastes
    // budget and makes the summary restate instructions back at the model.
    assert!(
        !input.contains("You are a test."),
        "the system prompt must not reach the summarizer: {input}"
    );

    let folded = summary_input(Some("earlier work"), &conversation());
    assert!(folded.contains("Summary so far:\nearlier work"));
    assert!(folded.contains("Fold these older messages into that summary:"));
    // A blank previous summary must not be restated.
    assert!(!summary_input(Some("   "), &conversation()).contains("Summary so far:"));
}

#[test]
fn summary_input_folds_tool_results_into_the_calls_that_made_them() {
    let history = vec![
        message("user", "look at the parser"),
        ChatMessage::from_response(
            Role::ASSISTANT,
            Some("Reading it now.".to_string()),
            vec![ToolCall::function(
                "c1",
                "read_file",
                r#"{"path":"src/parse.rs"}"#,
            )],
        ),
        tool_result("c1"),
    ];

    let input = summary_input(None, &history);
    // One line carries the call and its result...
    assert!(
        input.contains(r#"- read_file: {"path":"src/parse.rs"} →"#),
        "the call and its result must share one line: {input}"
    );
    // ...the result is flattened onto that line rather than replayed as its own
    // block, and there is no separate `TOOL RESULT:` row any more.
    assert!(
        !input.contains("TOOL RESULT:"),
        "tool output must not get its own row: {input}"
    );
    let tool_line = input
        .lines()
        .find(|line| line.starts_with("- read_file:"))
        .unwrap_or_default();
    assert!(
        tool_line.contains("ok") && tool_line.starts_with("- read_file:"),
        "the whole round must be one line: {input}"
    );
    // The facts are not in the prompt (that would duplicate the transcript);
    // they are appended to the stored summary instead, so they cannot be
    // dropped by the model.
    assert!(!input.contains("FILES TOUCHED:"), "{input}");
    let stored = with_facts("## Objective\n- read parser.", &history);
    assert!(
        stored.contains("- Observed files: src/parse.rs"),
        "{stored}"
    );
}

#[test]
fn summary_input_records_commands_and_skips_subagent_instructions() {
    let history = vec![
        message("user", "run the tests"),
        ChatMessage::from_response(
            Role::ASSISTANT,
            None,
            vec![
                ToolCall::function("c1", "bash", r#"{"command":"cargo test -p store"}"#),
                ToolCall::function(
                    "c2",
                    "subagent",
                    r#"{"task":"survey the store crate","agent":"explorer"}"#,
                ),
            ],
        ),
        tool_result("c1"),
        tool_result("c2"),
    ];

    let input = summary_input(None, &history);
    // A delegated child's task is that child's instruction, not something the
    // parent has to carry forward. It must not reach the summarizer at all.
    assert!(
        !input.contains("survey the store crate"),
        "subagent instructions must not be summarized as parent context: {input}"
    );
    // The command it ran is recorded mechanically, flattened onto one line.
    let stored = with_facts(
        "## Objective\n- run the tests.\n\n## Important Context\n- exact failure",
        &history,
    );
    assert!(
        stored.contains(
            "## Important Context\n- exact failure\n- Observed commands: cargo test -p store"
        ),
        "observed facts should be nested under Important Context: {stored}"
    );
    assert!(
        !stored.contains("survey the store crate"),
        "a delegated task is not a parent command: {stored}"
    );
    assert!(
        input.contains("- subagent: delegated to explorer"),
        "{input}"
    );
}

#[test]
fn summary_request_includes_previous_summary() {
    let request = summary_request(Some("earlier work"), &conversation());
    assert_eq!(request.len(), 2);
    assert_eq!(request[0].role, Role::SYSTEM);
    let prompt = request[1].content.as_deref().unwrap();
    assert!(prompt.contains("earlier work"));
    assert!(prompt.contains("USER: first question"));
}

#[test]
fn apply_keeps_the_system_prompt_and_summary() {
    let history = conversation();
    let split = split_index(&history, 3).unwrap();
    let compacted = apply(&history, "short summary", split);

    assert_eq!(compacted[0].content.as_deref(), Some("You are a test."));
    assert_eq!(compacted[1].role, Role::SYSTEM);
    assert!(
        compacted[1]
            .content
            .as_deref()
            .unwrap()
            .contains("short summary")
    );
    assert_eq!(compacted.len(), 2 + history.len() - split);
}

#[test]
fn usage_formats_tokens_and_percent() {
    let usage = ContextUsage::new(12_345, DEFAULT_CONTEXT_WINDOW);
    assert_eq!(usage.percent(), 2);
    assert_eq!(usage.label(), "12.3k/512k 2%");
    assert_eq!(usage.level(), ContextLevel::Normal);

    let small = ContextUsage::new(842, DEFAULT_CONTEXT_WINDOW);
    assert_eq!(small.label(), "842/512k 0%");

    let million = ContextUsage::new(1_000_000, 1_000_000);
    assert_eq!(million.label(), "1m/1m 100%");
}

#[test]
fn usage_levels_cross_warning_and_critical_thresholds() {
    let below = ContextUsage::new(100_000, 128_000);
    assert_eq!(below.percent(), 78);
    assert_eq!(below.level(), ContextLevel::Normal);

    let warning = ContextUsage::new(103_000, 128_000);
    assert_eq!(warning.percent(), 80);
    assert_eq!(warning.level(), ContextLevel::Warning);

    let critical = ContextUsage::new(122_000, 128_000);
    assert_eq!(critical.percent(), 95);
    assert_eq!(critical.level(), ContextLevel::Critical);

    let over = ContextUsage::new(200_000, 128_000);
    assert_eq!(over.percent(), 156);
    assert_eq!(over.level(), ContextLevel::Critical);
}

#[test]
fn alert_fires_once_per_upward_crossing_and_rearms() {
    let mut alert = ContextAlert::default();
    assert_eq!(alert.observe(ContextLevel::Normal), None);
    assert_eq!(
        alert.observe(ContextLevel::Warning),
        Some(ContextLevel::Warning)
    );
    // Staying at the same level (even across turns) must not re-trigger.
    assert_eq!(alert.observe(ContextLevel::Warning), None);
    assert_eq!(
        alert.observe(ContextLevel::Critical),
        Some(ContextLevel::Critical)
    );
    assert_eq!(alert.observe(ContextLevel::Critical), None);
    // Dropping back down re-arms the next crossing.
    assert_eq!(alert.observe(ContextLevel::Normal), None);
    assert_eq!(
        alert.observe(ContextLevel::Warning),
        Some(ContextLevel::Warning)
    );
    assert_eq!(alert.level(), Some(ContextLevel::Warning));
}

#[test]
fn a_still_full_alert_does_not_refire_after_compaction() {
    let mut alert = ContextAlert::default();
    // The crossing fires once.
    assert_eq!(
        alert.observe(ContextLevel::Critical),
        Some(ContextLevel::Critical)
    );
    // A compaction that did not help must NOT re-fire at the same level.
    assert_eq!(alert.observe(ContextLevel::Critical), None);
    // Dropping back down re-arms, but does not itself fire.
    assert_eq!(alert.observe(ContextLevel::Normal), None);
    // A later upward crossing still fires.
    assert_eq!(
        alert.observe(ContextLevel::Warning),
        Some(ContextLevel::Warning)
    );
}

#[test]
fn estimate_tokens_is_monotonic() {
    let small = estimate_tokens(&conversation());
    let mut longer = conversation();
    longer.push(message("user", &"word ".repeat(400)));
    assert!(estimate_tokens(&longer) > small);
}

#[tokio::test]
async fn compact_replaces_old_turns_with_a_summary() {
    let history = conversation();
    let mut seen_input = String::new();
    let compacted = compact(&history, 3, |input| {
        seen_input = input;
        async { Ok("the user asked four questions".to_string()) }
    })
    .await
    .unwrap()
    .unwrap();

    assert!(seen_input.contains("USER: first question"));
    assert!(!seen_input.contains("USER: fourth question"));
    // The Responses API takes one input string, so the instructions ride along
    // with the transcript instead of a separate system message.
    assert!(seen_input.starts_with(SUMMARY_SYSTEM_PROMPT));
    assert_eq!(compacted.summarized, 4);
    assert_eq!(compacted.kept, 4);
    assert_eq!(
        compacted.history[0].content.as_deref(),
        Some("You are a test.")
    );
    assert!(
        compacted.history[1]
            .content
            .as_deref()
            .unwrap()
            .contains("the user asked four questions")
    );
    assert_eq!(
        compacted.history.last().unwrap().content.as_deref(),
        Some("fourth answer")
    );
}

fn never_summarizes(_: String) -> std::future::Ready<Result<String>> {
    panic!("summarizer must not run for a short history");
}

/// The files and commands the folded turns touched end up in the *stored*
/// summary, because the model is told not to list them itself.
#[tokio::test]
async fn compact_appends_the_files_and_commands_to_the_summary() {
    let history = vec![
        message("system", "You are a test."),
        message("user", "read the parser and run the tests"),
        ChatMessage::from_response(
            Role::ASSISTANT,
            None,
            vec![
                ToolCall::function("c1", "read_file", r#"{"path":"src/parse.rs"}"#),
                ToolCall::function("c2", "bash", r#"{"command":"cargo test -p store"}"#),
            ],
        ),
        tool_result("c1"),
        tool_result("c2"),
        message("user", "now summarize"),
        message("assistant", "sure"),
        message("user", "third question"),
        message("assistant", "third answer"),
        message("user", "fourth question"),
        message("assistant", "fourth answer"),
    ];

    let compacted = compact(&history, 3, |_| async {
        Ok("GOAL: run the tests.".to_string())
    })
    .await
    .unwrap()
    .unwrap();

    assert!(
        compacted.summary.contains("GOAL: run the tests."),
        "{}",
        compacted.summary
    );
    assert!(
        compacted.summary.contains("- Observed files: src/parse.rs"),
        "the summary must carry the file: {}",
        compacted.summary
    );
    assert!(
        compacted
            .summary
            .contains("- Observed commands: cargo test -p store"),
        "the summary must carry the command: {}",
        compacted.summary
    );
    // The facts ride in the summary message the model is given, not off to the
    // side where they would be lost on resume.
    let given = compacted.history[1].content.as_deref().unwrap();
    assert!(given.contains("- Observed files: src/parse.rs"), "{given}");
}

#[tokio::test]
async fn compact_reports_nothing_to_do() {
    let history = conversation();
    let compacted = compact(&history, DEFAULT_KEEP_RECENT, never_summarizes)
        .await
        .unwrap();
    assert!(compacted.is_none());
}

#[test]
fn previous_summary_finds_the_compaction_brief() {
    let history = vec![
        message("system", "You are a test."),
        summary_message("GOAL: ship the parser.\nDONE: wrote the lexer."),
        message("user", "next"),
        message("assistant", "ok"),
    ];
    let previous = previous_summary(&history).unwrap();
    assert!(previous.contains("GOAL: ship the parser."), "{previous}");
    assert!(
        !previous.contains(SUMMARY_PREFIX),
        "the header is stripped: {previous}"
    );

    // A session with no summary, or a system message that merely mentions the
    // words, is not a summary.
    assert!(previous_summary(&conversation()).is_none());
    assert!(previous_summary(&[message(
        "system",
        "Do not say Summary of the conversation so far (older messages were compacted): unless asked."
    )])
    .is_none());
}

/// Compacting twice must accumulate. The first brief's text and the facts it
/// recorded reach the summarizer and the next stored summary; before this test
/// the second compaction dropped everything the first had preserved.
#[tokio::test]
async fn compact_folds_the_previous_summary_instead_of_replacing_it() {
    let history = vec![
        message("system", "You are a test."),
        summary_message("GOAL: ship the parser.\nFILES TOUCHED: src/lexer.rs"),
        message("user", "first question"),
        message("assistant", "first answer"),
        message("user", "second question"),
        message("assistant", "second answer"),
        message("user", "third question"),
        message("assistant", "third answer"),
    ];

    let mut seen_input = String::new();
    let compacted = compact(&history, 2, |input| {
        seen_input = input;
        async { Ok("GOAL: ship the parser.\nNEXT: wire the AST.".to_string()) }
    })
    .await
    .unwrap()
    .unwrap();

    assert!(
        seen_input.contains("Summary so far:\nGOAL: ship the parser."),
        "the previous brief must reach the summarizer: {seen_input}"
    );
    assert!(
        seen_input.contains("USER: first question"),
        "the new span must be folded in too: {seen_input}"
    );
    // The prior summary is a system row, so it is not replayed as transcript.
    assert!(
        !seen_input.contains("USER: GOAL: ship the parser."),
        "{seen_input}"
    );
    // Facts recorded by the earlier compaction survive even though the model
    // never repeated them.
    assert!(
        compacted.summary.contains("- Observed files: src/lexer.rs"),
        "the first brief's files must be carried: {}",
        compacted.summary
    );
    assert!(
        compacted.summary.contains("NEXT: wire the AST."),
        "{}",
        compacted.summary
    );
    assert_eq!(compacted.history[1].role, Role::SYSTEM);
    assert!(
        compacted.history[1]
            .content
            .as_deref()
            .unwrap()
            .contains("GOAL: ship the parser."),
        "the stored summary replaces the old one: {:?}",
        compacted.history[1].content
    );
}

#[test]
fn routine_build_and_test_commands_are_not_carried() {
    let history = vec![
        message("user", "verify"),
        ChatMessage::from_response(
            Role::ASSISTANT,
            None,
            vec![
                ToolCall::function("c1", "bash", r#"{"command":"cargo build"}"#),
                ToolCall::function("c2", "bash", r#"{"command":"cargo test"}"#),
            ],
        ),
    ];
    let stored = with_facts("GOAL: verify the change.", &history);
    assert!(
        !stored.contains("- Observed commands:"),
        "plain build/test commands are already documented: {stored}"
    );

    let with_filter = vec![
        message("user", "verify"),
        ChatMessage::from_response(
            Role::ASSISTANT,
            None,
            vec![ToolCall::function(
                "c1",
                "bash",
                r#"{"command":"cargo test -p store latest_root"}"#,
            )],
        ),
    ];
    let stored = with_facts("GOAL: verify the change.", &with_filter);
    assert!(
        stored.contains("- Observed commands: cargo test -p store latest_root"),
        "a command the next session cannot derive must survive: {stored}"
    );
}

#[tokio::test]
async fn compact_rejects_an_empty_summary() {
    let history = conversation();
    let error = compact(&history, 3, |_| async { Ok("   ".to_string()) })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("empty summary"));
}
