use super::*;

#[test]
fn streamed_deltas_extend_one_entry_and_end_closes_it() {
    let mut app = App::new("t");
    app.apply(Update::AssistantDelta("hel".to_string()));
    app.apply(Update::AssistantDelta("lo".to_string()));
    app.apply(Update::AssistantEnd);
    app.apply(Update::AssistantDelta("!".to_string()));

    assert_eq!(app.entries().len(), 2);
    assert_eq!(app.entries()[0].role, Role::Assistant);
    assert_eq!(app.entries()[0].text, "hello");
    assert_eq!(app.entries()[1].text, "!");
}


#[test]
fn streamed_thinking_is_separate_from_assistant_text() {
    let mut app = App::new("t");
    app.apply(Update::ThinkingDelta("hmm".to_string()));
    app.apply(Update::ThinkingEnd);
    app.apply(Update::AssistantDelta("answer".to_string()));

    let roles: Vec<Role> = app.entries().iter().map(|entry| entry.role).collect();
    assert_eq!(roles, vec![Role::Thinking, Role::Assistant]);
    assert_eq!(app.entries()[0].text, "hmm");
    assert_eq!(app.entries()[1].text, "answer");
}


#[test]
fn collapsed_thinking_stays_collapsed_for_later_streamed_blocks() {
    let mut app = App::new("t");
    app.apply(Update::ThinkingDelta("first reasoning".to_string()));
    app.apply(Update::ThinkingEnd);
    app.toggle_collapse(0);
    assert!(app.entries()[0].collapsed);

    // A steer starts a new provider response and therefore a new reasoning
    // entry. It should inherit the user's explicit collapse preference.
    app.apply(Update::ThinkingDelta("follow-up reasoning".to_string()));
    assert_eq!(app.entries().len(), 2);
    assert!(app.entries()[1].collapsed);
}

#[test]
fn expanding_thinking_makes_following_blocks_expanded() {
    let mut app = App::new("t");
    app.apply(Update::ThinkingDelta("first reasoning".to_string()));
    app.apply(Update::ThinkingEnd);
    app.toggle_collapse(0);
    app.toggle_collapse(0);

    app.apply(Update::ThinkingDelta("follow-up reasoning".to_string()));
    assert!(!app.entries()[1].collapsed);
}

#[test]
fn tool_calls_are_visible_before_results() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "read_file".to_string(),
        arguments: r#"{"path":"x"}"#.to_string(),
    });
    app.apply(Update::Tool {
        name: "read_file".to_string(),
        text: "[tool result: read_file]\nok".to_string(),
        is_error: false,
    });

    assert_eq!(app.entries()[0].role, Role::ToolCall);
    assert_eq!(app.entries()[0].text, r#"read_file({"path":"x"})"#);
    assert_eq!(app.entries()[1].role, Role::Tool);
}


#[test]
fn tool_output_is_hidden_until_ctrl_o_and_errors_always_show() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "grep".to_string(),
        arguments: r#"{"pattern":"foo"}"#.to_string(),
    });
    app.apply(Update::Tool {
        name: "grep".to_string(),
        text: "[tool result: grep]\nnoisy match output".to_string(),
        is_error: false,
    });
    app.apply(Update::Assistant("done".to_string()));

    let text = rendered(&app);
    assert!(text.contains(r#"grep({"pattern":"foo"})"#));
    assert!(text.contains("done"));
    assert!(!text.contains("noisy match output"));

    // Ctrl-O expands, and a second press collapses again.
    assert_eq!(app.handle_key(ctrl(KeyCode::Char('o'))), None);
    assert!(app.shows_tool_output());
    assert!(rendered(&app).contains("noisy match output"));
    app.handle_key(ctrl(KeyCode::Char('o')));
    assert!(!app.shows_tool_output());

    // Errors are never behind the toggle.
    app.apply(Update::Tool {
        name: "read_file".to_string(),
        text: "[tool error: read_file]\nmissing".to_string(),
        is_error: true,
    });
    assert!(rendered(&app).contains("missing"));
}


