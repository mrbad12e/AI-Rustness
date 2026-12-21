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
fn thinking_preserves_code_indentation_and_tabs() {
    let entries = vec![Entry::new(
        Role::Thinking,
        "\tfn example() {\n\t    let answer = 42;\n\t}",
    )];
    let lines = wrapped_lines(&entries, 40, false);
    let texts: Vec<String> = lines.0.iter().map(RenderedLine::text).collect();

    assert_eq!(
        texts,
        vec![
            "│     fn example() {",
            "│         let answer = 42;",
            "│     }",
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
    let text = lines
        .0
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
            .0
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.text.contains("bold") && span.style.bold)
    );
    assert!(
        lines
            .0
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
    app.set_effort_status(Some("xhigh→high".to_string()));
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
    assert!(rendered.contains("thinking:ON (xhigh→high)"));
    assert!(rendered.contains("next"));
    assert_eq!(
        cursor,
        Cursor {
            x: 2,
            y: 9,
            visible: true
        }
    );
}

#[test]
fn status_line_distinguishes_saved_effort_when_thinking_is_off() {
    let mut app = App::new("t");
    app.set_thinking(false);
    app.set_effort_status(Some("saved high".to_string()));

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 100, 10).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("thinking:OFF (saved high)"));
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

/// Height 10 leaves 7 transcript rows (title, status, input).
const TRANSCRIPT_ROWS: usize = 7;

/// Scrolls `app` up from the bottom of a drawn frame and returns the offset the
/// renderer settled on.
fn scroll_up_and_draw(app: &mut App, width: u16, height: u16, lines: usize) -> usize {
    let mut buffer = Vec::new();
    draw(&mut buffer, app, width, height).unwrap();
    app.scroll_up(lines);
    draw(&mut buffer, app, width, height).unwrap();
    app.scroll()
}

/// The rows a frame drew, read back through `row_to_entry` so the assertion is
/// about what the screen shows rather than about the buffer behind it.
fn visible_rows(app: &mut App, width: u16, height: u16, transcript_rows: usize) -> Vec<String> {
    let mut buffer = Vec::new();
    draw(&mut buffer, app, width, height).unwrap();
    let lines = wrapped_lines(app.entries(), width as usize, false)
        .0
        .iter()
        .map(RenderedLine::text)
        .collect::<Vec<_>>();
    let end = lines.len().saturating_sub(app.scroll());
    let start = end.saturating_sub(transcript_rows);
    assert_eq!(app.row_to_entry.len(), end - start);
    lines[start..end].to_vec()
}

/// An app scrolled up from the bottom of a `40x10` frame, with the rows it shows.
fn scrolled_app(rows: usize, scroll: usize) -> (App, Vec<String>) {
    let mut app = App::new("t");
    for index in 0..rows {
        app.apply(Update::User(format!("line {index}")));
    }
    let anchored = scroll_up_and_draw(&mut app, 40, 10, scroll);
    assert!(anchored > 0, "the frame must have room to scroll");
    let visible = visible_rows(&mut app, 40, 10, TRANSCRIPT_ROWS);
    (app, visible)
}

#[test]
fn a_scrolled_view_stays_anchored_when_growth_bypasses_revision() {
    // Anchoring used to be gated on `revision != last_revision`, so a mutation
    // that changed the wrapped lines without bumping it left the view anchored to
    // a stale line count and snapped it on the next frame. Growth is now derived
    // from the anchor alone, so the same lines must hold either way.
    let (mut app, before) = scrolled_app(40, 5);

    // Grow the transcript behind the renderer's back: no `set_render_state`, no
    // explicit revision bookkeeping, only new entries.
    app.apply(Update::Assistant(
        "appended without a revision bump".to_string(),
    ));
    let after = visible_rows(&mut app, 40, 10, TRANSCRIPT_ROWS);
    assert_eq!(before, after, "the view jumped when the transcript grew");
}

#[test]
fn a_scrolled_view_survives_the_transcript_shrinking() {
    // Rewind, `/clear` and a session switch all replace the transcript while the
    // view is scrolled up. Clamping the old offset against a smaller `max_scroll`
    // used to also rewrite `follow`, so the next frame snapped to the bottom.
    let (mut app, before) = scrolled_app(40, 5);
    assert_eq!(before.len(), TRANSCRIPT_ROWS);

    // A shorter transcript: fewer rows than the view was showing.
    app.reset("shrunk session");
    for index in 0..3 {
        app.apply(Update::User(format!("fresh {index}")));
    }
    let after = visible_rows(&mut app, 40, 10, TRANSCRIPT_ROWS);
    let lines = wrapped_lines(app.entries(), 40, false).0.len();
    assert!(
        app.scroll() == 0,
        "a shrunken transcript must not leave the view scrolled: {}",
        app.scroll()
    );
    assert_eq!(
        after,
        &wrapped_lines(app.entries(), 40, false)
            .0
            .iter()
            .map(RenderedLine::text)
            .collect::<Vec<_>>()[..lines.min(TRANSCRIPT_ROWS)],
        "the whole shrunken transcript must be visible, not clipped to its top"
    );
    assert_eq!(before.len(), TRANSCRIPT_ROWS);
}

#[test]
fn a_scrolled_view_keeps_its_position_when_the_entry_cap_drains() {
    // `MAX_ENTRIES` drains the oldest rows, shifting every surviving line up by
    // the same amount. The anchor is measured from the *oldest* line, so the view
    // must travel with the drain instead of sliding toward the bottom.
    let (mut app, before) = scrolled_app(40, 5);

    // Past the cap: the oldest entry is dropped and the buffer stops growing.
    for index in 0..2_001 {
        app.apply(Update::User(format!("filler {index}")));
    }
    assert_eq!(app.entries().len(), 2_000, "the cap must hold");
    let after = visible_rows(&mut app, 40, 10, TRANSCRIPT_ROWS);
    assert_eq!(
        before.last(),
        after.last(),
        "the bottom of the view must not slide during the entry-cap drain"
    );
    assert_eq!(before.len(), after.len());
}

#[test]
fn a_scrolled_view_stays_put_while_the_viewport_is_resized() {
    // A taller or narrower terminal changes `max_scroll` with no chat update at
    // all. The anchor must survive that, or a resize while reading back through a
    // transcript throws the reader to the bottom.
    let (mut app, before) = scrolled_app(40, 5);

    // Taller: more transcript rows, so the scroll limit shrinks. The view keeps
    // its rows rather than being clamped to the new bottom.
    let taller = visible_rows(&mut app, 40, 16, 13);
    assert_eq!(
        taller.last().unwrap(),
        before.last().unwrap(),
        "a taller terminal moved the anchored view"
    );
    assert!(
        !app.follow(),
        "a resize must not pull a scrolled-up view back to the bottom"
    );

    // Narrower: the same text wraps into more lines, so `max_scroll` grows.
    let mut narrow = App::new("t");
    for index in 0..40 {
        narrow.apply(Update::User(format!("line {index}")));
    }
    scroll_up_and_draw(&mut narrow, 40, 10, 5);
    let wide_rows = visible_rows(&mut narrow, 40, 10, TRANSCRIPT_ROWS);
    draw(&mut Vec::new(), &mut narrow, 24, 10).unwrap();
    let narrow_rows = visible_rows(&mut narrow, 24, 10, TRANSCRIPT_ROWS);
    assert_eq!(
        wide_rows.len(),
        narrow_rows.len(),
        "a narrower terminal must not clip the anchored view"
    );
    assert!(narrow.scroll() > 0, "the view must still be scrolled up");
}

#[test]
fn end_stream_keeps_the_rendered_frame_current() {
    // `end_stream` clears the `streaming` flag without bumping `revision` or
    // invalidating the layout cache. Nothing reads `streaming` to decide what to
    // *draw* today, so pin that the frame after a stream ends is byte-identical
    // to the one before it: a stale cache would otherwise show the old text.
    let mut app = App::new("t");
    app.apply(Update::AssistantDelta("hel".to_string()));
    app.apply(Update::AssistantDelta("lo".to_string()));
    let before = draw_screen(&mut app, 40, 10);

    app.apply(Update::AssistantEnd);
    let after = draw_screen(&mut app, 40, 10);
    assert_eq!(
        before, after,
        "end_stream changed the frame it should not have"
    );

    assert_eq!(app.entries().len(), 1);
    assert_eq!(app.entries()[0].text, "hello");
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
