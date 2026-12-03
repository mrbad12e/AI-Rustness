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
    let cursor = draw(&mut buffer, &app, 40, 10).unwrap();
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
fn draw_uses_the_last_lines_when_scrolled_to_bottom() {
    let mut app = App::new("t");
    for index in 0..20 {
        app.apply(Update::User(format!("line {index}")));
    }

    let mut buffer = Vec::new();
    draw(&mut buffer, &app, 40, 8).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    assert!(rendered.contains("line 19"));
    assert!(!rendered.contains("line 0"));
}
