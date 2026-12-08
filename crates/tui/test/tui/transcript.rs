use super::*;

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
    let lines = wrapped_lines(&entries, 12, false);
    let texts: Vec<String> = lines.0.iter().map(RenderedLine::text).collect();
    assert_eq!(texts, vec!["hello", "thinking", "world"]);
    assert!(lines.0.iter().all(|line| line.width() <= 12));

    let wide = wrapped_lines(&entries, 40, false);
    let narrow = wrapped_lines(&entries, 8, false);
    assert!(wide.0.iter().all(|line| line.width() <= 40));
    assert!(narrow.0.iter().all(|line| line.width() <= 8));
    assert!(
        wide.0.iter().map(RenderedLine::text).collect::<Vec<_>>()
            != narrow.0.iter().map(RenderedLine::text).collect::<Vec<_>>()
    );

    // Regression: a word that does not fit is moved whole to the next line
    // instead of being split at the boundary.
    let entries = vec![Entry::new(Role::Assistant, "aa thinking")];
    let lines = wrapped_lines(&entries, 10, false);
    let texts: Vec<String> = lines.0.iter().map(RenderedLine::text).collect();
    assert_eq!(texts, vec!["aa", "thinking"]);
}


#[test]
fn long_unbreakable_words_are_split_only_when_needed() {
    let entries = vec![Entry::new(Role::User, "abcdefghijklmnop")];
    let lines = wrapped_lines(&entries, 10, false);
    assert!(lines.0.iter().all(|line| line.width() <= 10));
    assert_eq!(lines.0[0].text(), "▌ abcdefgh");
    assert_eq!(lines.0[1].text(), "  ijklmnop");
}


#[test]
fn assistant_markdown_is_rendered_without_syntax_markers() {
    let markdown = "# Heading\n\nThis is **bold**, *italic*, and `code`.\n\n| Name | Value |\n|:-----|------:|\n| one  | 1     |\n| two  | 2     |";
    let entries = vec![Entry::new(Role::Assistant, markdown)];
    let lines = wrapped_lines(&entries, 50, false);
    let text = lines.0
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
        lines.0
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.text.contains("bold") && span.style.bold)
    );
    assert!(
        lines.0
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.text.contains("italic") && span.style.italic)
    );
}


#[test]
fn code_blocks_do_not_apply_inline_markdown() {
    let entries = vec![Entry::new(Role::Assistant, "```text\n**not bold**\n```")];
    let lines = wrapped_lines(&entries, 40, false);
    let text = lines
        .0
        .iter()
        .map(RenderedLine::text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("**not bold**"));
    assert!(
        !lines
        .0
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
    assert_eq!(cursor, Cursor { x: 2, y: 9, visible: true });
}


#[test]
fn status_line_shows_context_usage() {
    let mut app = App::new("t");
    app.apply(Update::ContextUsage(ContextUsage {
        text: "12.3k/128k 10%".to_string(),
        level: ContextLevel::Normal,
    }));

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 100, 10).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    // The label is its own styled span, so ANSI resets split it from "ctx".
    assert!(rendered.contains("ctx"));
    assert!(rendered.contains("12.3k/128k 10%"));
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
    let before_lines = wrapped_lines(app.entries(), 40, false);
    let before = before_lines.0.len().saturating_sub(transcript_rows);
    let visible_before: Vec<String> = before_lines.0
        [before_lines.0.len() - anchored - transcript_rows..before_lines.0.len() - anchored]
        .iter()
        .map(RenderedLine::text)
        .collect();

    app.apply(Update::AssistantDelta(
        "\n\n# Heading\n\nbody text\n\n- one\n- two\n- three\n".to_string(),
    ));
    let after_lines = wrapped_lines(app.entries(), 40, false);
    let after = after_lines.0.len().saturating_sub(transcript_rows);
    assert!(after > before);

    draw(&mut buffer, &mut app, 40, 10).unwrap();
    assert_eq!(app.scroll(), anchored + (after - before));

    let visible_after: Vec<String> = after_lines.0
        [after_lines.0.len() - app.scroll() - transcript_rows..after_lines.0.len() - app.scroll()]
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


