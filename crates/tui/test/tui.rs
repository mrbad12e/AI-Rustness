//! Unit tests for the `tui` crate. These never touch a real terminal.

use super::*;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL)
}

#[test]
fn typing_submits_and_clears_input() {
    let mut app = App::new("test");
    for ch in "hello".chars() {
        assert_eq!(app.handle_key(key(KeyCode::Char(ch))), None);
    }
    assert_eq!(app.input(), "hello");
    assert_eq!(app.cursor(), 5);

    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("hello".to_string()))
    );
    assert_eq!(app.input(), "");
    assert_eq!(app.cursor(), 0);
}

#[test]
fn empty_input_does_not_submit() {
    let mut app = App::new("test");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    app.set_input("   ");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
}

#[test]
fn busy_input_stays_editable_but_does_not_submit() {
    let mut app = App::new("test");
    app.set_input("hello");
    app.set_busy(true);
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert_eq!(app.input(), "hello");

    app.handle_key(key(KeyCode::Backspace));
    assert_eq!(app.input(), "hell");
}

#[test]
fn editing_handles_unicode_and_cursor_moves() {
    let mut app = App::new("test");
    app.set_input("aé日z");
    app.move_home();
    app.move_right();
    app.insert_char('X');
    assert_eq!(app.input(), "aXé日z");

    app.move_end();
    app.backspace();
    assert_eq!(app.input(), "aXé日");

    app.move_home();
    app.delete();
    assert_eq!(app.input(), "Xé日");

    app.set_input("one two three");
    app.move_end();
    app.delete_word();
    assert_eq!(app.input(), "one two ");
}

#[test]
fn control_keys_quit_and_toggle_thinking() {
    let mut app = App::new("test");
    assert_eq!(app.handle_key(ctrl(KeyCode::Char('c'))), Some(Action::Quit));
    assert_eq!(
        app.handle_key(ctrl(KeyCode::Char('t'))),
        Some(Action::ToggleThinking)
    );
}

#[test]
fn paste_sanitizes_newlines() {
    let mut app = App::new("test");
    app.handle_event(Event::Paste("first\nsecond\r\nthird".to_string()));
    assert_eq!(app.input(), "first second  third");
}

#[test]
fn scrolling_moves_away_from_and_back_to_bottom() {
    let mut app = App::new("test");
    app.scroll_up(3);
    assert_eq!(app.scroll(), 3);
    app.scroll_down(1);
    assert_eq!(app.scroll(), 2);
    app.scroll_down(10);
    assert_eq!(app.scroll(), 0);
}

#[test]
fn updates_are_applied_to_the_transcript() {
    let mut app = App::new("test");
    app.apply(Update::User("hi".to_string()));
    app.apply(Update::Assistant("hello".to_string()));
    app.apply(Update::Thinking("hmm".to_string()));
    app.apply(Update::Tool {
        name: "read_file".to_string(),
        text: "[tool result: read_file]\nok".to_string(),
        is_error: false,
    });
    app.apply(Update::Tool {
        name: "read_file".to_string(),
        text: "[tool error: read_file]\nmissing".to_string(),
        is_error: true,
    });

    let roles: Vec<Role> = app.entries().iter().map(|entry| entry.role).collect();
    assert_eq!(
        roles,
        vec![
            Role::User,
            Role::Assistant,
            Role::Thinking,
            Role::Tool,
            Role::Error
        ]
    );
}

#[test]
fn wrapping_is_word_aware_and_reflows_on_resize() {
    let entries = vec![Entry::new(Role::Assistant, "hello thinking world")];
    let lines = wrapped_lines(&entries, 12);
    let texts: Vec<String> = lines.iter().map(RenderedLine::text).collect();
    assert_eq!(texts, vec!["hello", "thinking", "world"]);
    assert!(lines.iter().all(|line| line.width() <= 12));

    let wide = wrapped_lines(&entries, 40);
    let narrow = wrapped_lines(&entries, 8);
    assert!(wide.iter().all(|line| line.width() <= 40));
    assert!(narrow.iter().all(|line| line.width() <= 8));
    assert!(
        wide.iter().map(RenderedLine::text).collect::<Vec<_>>()
            != narrow.iter().map(RenderedLine::text).collect::<Vec<_>>()
    );

    // Regression: a word that does not fit is moved whole to the next line
    // instead of being split at the boundary.
    let entries = vec![Entry::new(Role::Assistant, "aa thinking")];
    let lines = wrapped_lines(&entries, 10);
    let texts: Vec<String> = lines.iter().map(RenderedLine::text).collect();
    assert_eq!(texts, vec!["aa", "thinking"]);
}

#[test]
fn long_unbreakable_words_are_split_only_when_needed() {
    let entries = vec![Entry::new(Role::User, "abcdefghijklmnop")];
    let lines = wrapped_lines(&entries, 10);
    assert!(lines.iter().all(|line| line.width() <= 10));
    assert_eq!(lines[0].text(), "▌ abcdefgh");
    assert_eq!(lines[1].text(), "  ijklmnop");
}

#[test]
fn assistant_markdown_is_rendered_without_syntax_markers() {
    let markdown = "# Heading\n\nThis is **bold**, *italic*, and `code`.\n\n| Name | Value |\n|:-----|------:|\n| one  | 1     |\n| two  | 2     |";
    let entries = vec![Entry::new(Role::Assistant, markdown)];
    let lines = wrapped_lines(&entries, 50);
    let text = lines
        .iter()
        .map(RenderedLine::text)
        .collect::<Vec<_>>()
        .join("\n");

    assert!(text.contains("Heading"));
    assert!(text.contains("bold"));
    assert!(text.contains("italic"));
    assert!(text.contains("code"));
    assert!(text.contains("│ Name"));
    assert!(text.contains("┌"));
    assert!(!text.contains("**"));
    assert!(!text.contains("# Heading"));
    assert!(
        lines
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.text.contains("bold") && span.style.bold)
    );
    assert!(
        lines
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.text.contains("italic") && span.style.italic)
    );
}

#[test]
fn code_blocks_do_not_apply_inline_markdown() {
    let entries = vec![Entry::new(Role::Assistant, "```text\n**not bold**\n```")];
    let lines = wrapped_lines(&entries, 40);
    let text = lines
        .iter()
        .map(RenderedLine::text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("**not bold**"));
    assert!(
        !lines
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.text.contains("not bold") && span.style.bold)
    );
}

#[test]
fn draw_writes_content_and_positions_cursor() {
    let mut app = App::new("harness");
    app.set_thinking(true);
    app.apply(Update::User("hello".to_string()));
    app.apply(Update::Assistant("hi there".to_string()));
    app.set_input("next");
    app.move_home();

    let mut buffer = Vec::new();
    let cursor = draw(&mut buffer, &mut app, 40, 10).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    assert!(rendered.contains("harness"));
    assert!(rendered.contains("▌"));
    assert!(rendered.contains("hello"));
    assert!(rendered.contains("hi there"));
    assert!(!rendered.contains("You: "));
    assert!(!rendered.contains("Assistant: "));
    assert!(rendered.contains("thinking:ON"));
    assert!(rendered.contains("next"));
    assert_eq!(cursor, Cursor { x: 2, y: 9 });
}

#[test]
fn streaming_keeps_a_scrolled_view_anchored() {
    let mut app = App::new("t");
    for index in 0..40 {
        app.apply(Update::User(format!("line {index}")));
    }

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 40, 10).unwrap();
    app.scroll_up(5);
    draw(&mut buffer, &mut app, 40, 10).unwrap();
    let anchored = app.scroll();
    assert!(anchored > 0);

    // Height 10 leaves 7 transcript rows (title, status, input).
    let transcript_rows = 7;
    let before_lines = wrapped_lines(app.entries(), 40);
    let before = before_lines.len().saturating_sub(transcript_rows);
    let visible_before: Vec<String> = before_lines
        [before_lines.len() - anchored - transcript_rows..before_lines.len() - anchored]
        .iter()
        .map(RenderedLine::text)
        .collect();

    app.apply(Update::AssistantDelta(
        "\n\n# Heading\n\nbody text\n\n- one\n- two\n- three\n".to_string(),
    ));
    let after_lines = wrapped_lines(app.entries(), 40);
    let after = after_lines.len().saturating_sub(transcript_rows);
    assert!(after > before);

    draw(&mut buffer, &mut app, 40, 10).unwrap();
    assert_eq!(app.scroll(), anchored + (after - before));

    let visible_after: Vec<String> = after_lines
        [after_lines.len() - app.scroll() - transcript_rows..after_lines.len() - app.scroll()]
        .iter()
        .map(RenderedLine::text)
        .collect();
    assert_eq!(visible_before, visible_after);

    // Following still pins the view to the newest lines.
    app.scroll_to_bottom();
    app.apply(Update::AssistantDelta("\n\nmore content\n".to_string()));
    draw(&mut buffer, &mut app, 40, 10).unwrap();
    assert_eq!(app.scroll(), 0);
}

#[test]
fn draw_uses_the_last_lines_when_scrolled_to_bottom() {
    let mut app = App::new("t");
    for index in 0..20 {
        app.apply(Update::User(format!("line {index}")));
    }

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 40, 8).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    assert!(rendered.contains("line 19"));
    assert!(!rendered.contains("line 0"));
}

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
fn session_picker_navigates_and_selects() {
    let mut app = App::new("t");
    assert_eq!(
        app.handle_key(ctrl(KeyCode::Char('s'))),
        Some(Action::OpenSessions)
    );

    app.apply(Update::Sessions(vec![
        SessionChoice {
            id: "a".to_string(),
            title: "Alpha".to_string(),
            detail: "2 msgs".to_string(),
        },
        SessionChoice {
            id: "b".to_string(),
            title: "Beta".to_string(),
            detail: "4 msgs".to_string(),
        },
    ]));
    assert_eq!(app.picker().map(|picker| picker.selected), Some(0));

    assert_eq!(app.handle_key(key(KeyCode::Down)), None);
    assert_eq!(app.picker().map(|picker| picker.selected), Some(1));
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::PickSession("b".to_string()))
    );

    app.handle_key(key(KeyCode::Esc));
    assert!(app.picker().is_none());
}

#[test]
fn scroll_shortcuts_jump_and_render_the_picker() {
    let mut app = App::new("t");
    for index in 0..30 {
        app.apply(Update::User(format!("line {index}")));
    }

    app.scroll_to_top();
    assert!(app.scroll() > 0);

    // The renderer clamps the top sentinel; Down then moves exactly one line.
    let mut top_buffer = Vec::new();
    draw(&mut top_buffer, &mut app, 40, 10).unwrap();
    let top = app.scroll();
    assert!(top > 0);
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.scroll(), top - 1);

    app.handle_key(ctrl(KeyCode::End));
    assert_eq!(app.scroll(), 0);
    app.handle_key(ctrl(KeyCode::Home));
    assert!(app.scroll() > 0);

    app.apply(Update::Sessions(vec![SessionChoice {
        id: "a".to_string(),
        title: "Alpha".to_string(),
        detail: "2 msgs".to_string(),
    }]));
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 60, 20).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("Sessions"));
    assert!(rendered.contains("Alpha"));
    assert!(rendered.contains("Sessions  ·"));
}
