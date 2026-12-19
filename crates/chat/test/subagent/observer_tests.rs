use super::*;

#[test]
fn a_streamed_block_is_labelled_once_not_per_delta() {
    // The label must appear exactly once across a multi-delta block, and the
    // streamed text itself must pass through intact and unmodified.
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "find the parser".to_string(),
        },
    );

    observer.assistant_delta("Hel");
    observer.assistant_delta("lo");
    observer.assistant_delta(" world");
    observer.assistant_end();

    observer.thinking_delta("plan");
    observer.thinking_delta("ning");
    observer.thinking_end();

    assert_eq!(
        recorded.attributions(),
        vec!["[subagent:explorer]", "[subagent:explorer]"],
        "one attribution per block, not one per delta"
    );
    assert_eq!(recorded.assistant(), "Hello world");
    assert_eq!(recorded.thinking(), "planning");
    // The labelled text path still happens; assistant_end emits one Message
    // because text was accumulated.
    assert_eq!(recorded.events().len(), 1);
    assert_eq!(recorded.started().len(), 0);
    assert_eq!(recorded.finished().len(), 0);

    // A second block re-announces (flags reset at *_end), which is the only
    // reason this can be asserted at all: the borrow above spans both blocks.
    observer.assistant_delta("again");
    observer.assistant_end();
    assert_eq!(
        recorded.attributions(),
        vec![
            "[subagent:explorer]",
            "[subagent:explorer]",
            "[subagent:explorer]",
        ],
        "a new block re-announces"
    );
}

#[test]
fn tool_call_and_result_stay_labelled() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "run tools".to_string(),
        },
    );

    observer.tool_call("read_file", "{\"path\":\"x\"}");
    observer.tool_result("read_file", "ok", false);
    observer.tool_call("bash", "cargo test");
    observer.tool_result("bash", "fail", true);

    assert_eq!(
        recorded.tool_calls(),
        vec!["subagent:explorer:read_file", "subagent:explorer:bash"]
    );
    assert_eq!(
        recorded.tool_results(),
        vec!["subagent:explorer:read_file", "subagent:explorer:bash"]
    );
    // One ToolCall event per tool call, in addition to the labelled text.
    let events = recorded.events();
    let tool_calls: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, SubagentEvent::ToolCall { .. }))
        .collect();
    assert_eq!(tool_calls.len(), 2);
    // A multi-line argument produces a detail with no newline.
    observer.tool_call("bash", "cargo build\n&& cargo test\n");
    let events = recorded.events();
    let last = events.last().unwrap();
    assert!(
        matches!(last, SubagentEvent::ToolCall { detail, .. } if !detail.contains('\n')),
        "detail must not contain a newline: {last:?}"
    );
    assert!(
        matches!(last, SubagentEvent::ToolCall { tool, .. } if tool == "bash"),
        "expected bash tool call: {last:?}"
    );
}

#[test]
fn a_tool_call_detail_is_one_bounded_line() {
    // A `write_file` body or a long `bash` script must not reach the UI intact:
    // the pane draws a single row, and an unbounded detail would either be
    // clipped arbitrarily at draw time or pinned in the App.
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "run tools".to_string(),
        },
    );

    let arguments = format!(
        r#"{{"path":"src/main.rs","old_str":"{}"}}"#,
        "x".repeat(4_000)
    );
    observer.tool_call("str_replace", &arguments);

    let events = recorded.events();
    let detail = match events.last() {
        Some(SubagentEvent::ToolCall { detail, .. }) => detail,
        other => panic!("expected a tool call event, got {other:?}"),
    };
    // Path tools report the path, not the whole argument blob.
    assert_eq!(detail, "src/main.rs");

    // And a tool with no recognised field is clipped, not passed through.
    let long = format!(r#"{{"pattern":"{}"}}"#, "y".repeat(4_000));
    observer.tool_call("grep", &long);
    let events = recorded.events();
    let detail = match events.last() {
        Some(SubagentEvent::ToolCall { detail, .. }) => detail,
        other => panic!("expected a tool call event, got {other:?}"),
    };
    assert!(
        detail.chars().count() <= 121,
        "detail must be bounded, got {} chars",
        detail.chars().count()
    );
    assert!(
        !detail.contains('\n'),
        "detail must be one line: {detail:?}"
    );
}

#[test]
fn error_and_warning_produce_warning_events() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
        },
    );

    observer.error("boom");
    observer.warning("careful");

    let events = recorded.events();
    let warnings: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, SubagentEvent::Warning { .. }))
        .collect();
    assert_eq!(warnings.len(), 2);
}

#[test]
fn at_most_one_message_per_assistant_end() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
        },
    );

    observer.assistant_delta("part one");
    observer.assistant_delta("part two");
    observer.assistant_end();

    let events = recorded.events();
    let messages: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, SubagentEvent::Message { .. }))
        .collect();
    assert_eq!(messages.len(), 1);
    assert!(
        matches!(messages[0], SubagentEvent::Message { text } if text == "part onepart two"),
        "expected concatenated message: {messages:?}"
    );

    observer.assistant_delta("again");
    observer.assistant_end();
    let events = recorded.events();
    let messages: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, SubagentEvent::Message { .. }))
        .collect();
    assert_eq!(messages.len(), 2);
}

#[test]
fn a_persona_less_child_is_labelled_plain_subagent() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: String::new(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
        },
    );

    observer.assistant_delta("hi");
    observer.assistant_end();

    assert_eq!(recorded.attributions(), vec!["[subagent]"]);
    assert_eq!(recorded.attribution_ends(), 1);
    assert_eq!(recorded.assistant(), "hi");
}

#[test]
fn attribution_end_fires_once_per_announced_block() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
        },
    );

    observer.assistant_delta("Hel");
    observer.assistant_delta("lo");
    observer.assistant_end();

    observer.thinking_delta("plan");
    observer.thinking_delta("ning");
    observer.thinking_end();

    observer.assistant_delta("again");
    observer.assistant_end();

    assert_eq!(
        recorded.attribution_ends(),
        3,
        "one end per announced block"
    );
}

#[test]
fn attribution_end_not_emitted_for_non_streamed_block() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
        },
    );

    // A non-streamed assistant() call never announced, so no end.
    observer.assistant("plain answer");
    observer.assistant_end();

    assert!(recorded.attributions().is_empty());
    assert_eq!(recorded.attribution_ends(), 0);
}

#[test]
fn attribution_end_not_emitted_for_end_without_delta() {
    let recorded = Labelled::default();
    let mut sink = recorded.clone();
    let mut observer = DelegationObserver::new(
        &mut sink,
        SubagentInfo {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
        },
    );

    observer.assistant_end();

    assert!(recorded.attributions().is_empty());
    assert_eq!(recorded.attribution_ends(), 0);
}
