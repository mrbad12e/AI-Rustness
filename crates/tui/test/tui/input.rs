use super::*;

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
fn info_entries_keep_source_newlines() {
    let mut app = App::new("test");
    app.apply(Update::Info(
        "Commands:\n  /compact  summarise\n  /agents  manage".to_string(),
    ));
    let rendered = rendered(&app);
    let compact = rendered.lines().find(|line| line.contains("/compact"));
    let agents = rendered.lines().find(|line| line.contains("/agents"));
    assert!(compact.is_some(), "missing /compact: {rendered}");
    assert!(agents.is_some(), "missing /agents: {rendered}");
    assert_ne!(compact, agents, "commands were collapsed onto one line");
}


#[test]
fn empty_input_does_not_submit() {
    let mut app = App::new("test");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    app.set_input("   ");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
}


#[test]
fn busy_input_stays_editable_and_enter_steers_the_running_turn() {
    let mut app = App::new("test");
    app.set_input("hello");
    app.set_busy(true);
    // Enter while busy no longer silently swallows the text: it becomes a
    // steering message, and the input is cleared so the next message can be typed.
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Steer("hello".to_string()))
    );
    assert_eq!(app.input(), "");

    // Editing still works while busy.
    app.set_input("abc");
    app.handle_key(key(KeyCode::Backspace));
    assert_eq!(app.input(), "ab");
    app.handle_key(key(KeyCode::Char('d')));
    assert_eq!(app.input(), "abd");
}


#[test]
fn empty_input_does_not_steer_a_busy_turn() {
    let mut app = App::new("test");
    app.set_busy(true);
    app.set_input("   ");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert_eq!(app.input(), "   ");
}


#[test]
fn answer_started_tracks_whether_the_model_is_writing() {
    let mut app = App::new("test");
    app.apply(Update::Busy(true));
    assert!(!app.streaming_answer());

    // Thinking and tool rows are not answers: steering them can wait for the
    // next tool boundary instead of cancelling the turn.
    app.apply(Update::ThinkingDelta("considering…".to_string()));
    assert!(!app.streaming_answer());
    app.apply(Update::ToolCall {
        name: "read_file".to_string(),
        arguments: "{}".to_string(),
    });
    assert!(!app.streaming_answer());

    app.apply(Update::AssistantDelta("Here is".to_string()));
    assert!(app.streaming_answer());

    // A new turn resets the flag.
    app.apply(Update::Busy(false));
    app.apply(Update::Busy(true));
    assert!(!app.streaming_answer());
}


#[test]
fn steered_messages_render_where_they_reached_the_model() {
    let mut app = App::new("test");
    app.apply(Update::User("do the thing".to_string()));
    app.apply(Update::ToolCall {
        name: "read_file".to_string(),
        arguments: "{}".to_string(),
    });
    app.apply(Update::Steered {
        text: "also check the tests".to_string(),
    });
    let rendered = rendered(&app);
    assert!(rendered.contains("also check the tests"), "{rendered}");
    assert!(rendered.contains("(steering)"), "{rendered}");
    // It lands after the tool call it steered, not at the top.
    let user = rendered.find("do the thing").unwrap();
    let steer = rendered.find("also check the tests").unwrap();
    assert!(user < steer, "{rendered}");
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
fn control_c_quits() {
    let mut app = App::new("test");
    assert_eq!(app.handle_key(ctrl(KeyCode::Char('c'))), Some(Action::Quit));
}


#[test]
fn shift_enter_inserts_a_newline_in_the_chat_input() {
    let mut app = App::new("t");
    for ch in "first".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.handle_key(shift(KeyCode::Enter)), None);
    for ch in "second".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.input(), "first\nsecond");
    assert_eq!(app.cursor(), 12);

    // A plain Enter still submits the multi-line message.
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("first\nsecond".to_string()))
    );
}


#[test]
fn alt_enter_is_a_newline_fallback() {
    let mut app = App::new("t");
    app.set_input("a");
    assert_eq!(app.handle_key(alt(KeyCode::Enter)), None);
    assert_eq!(app.input(), "a\n");
    app.handle_key(key(KeyCode::Char('b')));
    assert_eq!(app.input(), "a\nb");
}


#[test]
fn paste_preserves_multi_line_text() {
    let mut app = App::new("test");
    app.handle_event(Event::Paste("first\nsecond\r\nthird\rfourth".to_string()));
    assert_eq!(app.input(), "first\nsecond\nthird\nfourth");
}


#[test]
fn multi_line_input_wraps_and_keeps_the_cursor_visible() {
    let mut app = App::new("t");
    app.set_input("first\nsecond");

    let mut buffer = Vec::new();
    let cursor = draw(&mut buffer, &mut app, 40, 10).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    assert!(rendered.contains("first"));
    assert!(rendered.contains("second"));
    // Height 10 reserves one status row: two input rows start at row 8.
    assert_eq!(cursor, Cursor { x: 8, y: 9, visible: true });
}


#[test]
fn a_leading_newline_does_not_show_the_placeholder() {
    let mut app = App::new("t");
    app.set_input("\nhello");

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 40, 10).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    assert!(!rendered.contains("Type a message"));
    assert!(rendered.contains("hello"));
}


#[test]
fn long_input_wraps_and_does_not_hide_the_status_line() {
    let mut app = App::new("t");
    app.set_input(&"x".repeat(200));

    let mut buffer = Vec::new();
    let cursor = draw(&mut buffer, &mut app, 20, 8).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    assert!(rendered.contains("thinking:ON"));
    assert_eq!(cursor.y, 7);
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
fn scrollbar_thumb_tracks_the_visible_window() {
    // Content that fits has no scrollbar at all.
    assert_eq!(crate::render::scrollbar_thumb(5, 10, 0), None);
    // A long transcript has a minimal thumb at the bottom while following, and
    // at the top once scrolled all the way up.
    assert_eq!(crate::render::scrollbar_thumb(100, 10, 0), Some((9, 1)));
    assert_eq!(crate::render::scrollbar_thumb(100, 10, 90), Some((0, 1)));
    // A thumb is never shorter than one row even when the viewport is small.
    assert_eq!(crate::render::scrollbar_thumb(11, 10, 0), Some((1, 9)));
}


#[test]
fn transcript_draws_a_scrollbar_only_when_it_overflows() {
    let mut app = App::new("t");
    for index in 0..40 {
        app.push(Role::Info, format!("row {index}"));
    }
    let screen = draw_screen(&mut app, 60, 12);
    assert!(screen.contains('┃'), "a long transcript must show a thumb: {screen}");

    let mut short = App::new("t");
    short.push(Role::Info, "only row");
    let screen = draw_screen(&mut short, 60, 12);
    assert!(
        !screen.contains('┃'),
        "content that fits must not draw a thumb: {screen}"
    );
}


#[test]
fn the_scrollbar_leaves_nothing_to_copy() {
    // A terminal selection copies every character it drags over, so a
    // full-height `│` track put a box glyph on every row of a copied command or
    // URL. Only the thumb is painted now.
    let mut app = App::new("t");
    for index in 0..40 {
        app.push(Role::Info, format!("row {index}"));
    }
    let screen = draw_screen(&mut app, 60, 12);
    assert!(screen.contains('┃'), "a long transcript must show a thumb: {screen}");
    assert!(
        !screen.contains('│'),
        "the track must not be drawn into the copied text: {screen}"
    );

    // Releasing capture (Ctrl-G, `/mouse off`) is the documented copy path: a
    // scrollbar nothing can click must not be in the selection either.
    app.set_mouse_capture(false);
    let screen = draw_screen(&mut app, 60, 12);
    assert!(
        !screen.contains('┃'),
        "no thumb while the mouse is released: {screen}"
    );
}

/// Starts a shell through the same path `Ctrl-B` uses.
fn start_background(app: &mut App, command: &str) -> u32 {
    app.set_input(command);
    app.handle_key(ctrl(KeyCode::Char('b')));
    app.shells()
        .shells()
        .last()
        .map(|shell| shell.id())
        .expect("a shell started")
}

#[test]
fn an_idle_tick_does_not_ask_for_a_repaint() {
    // The status line no longer animates, so the loop must not redraw every frame:
    // a full-screen clear ~30 times a second read as flicker. `tick` is the poll
    // that finds a finished background shell, and it has to say whether reaping one
    // changed the screen.
    let mut app = App::new("test");
    assert!(!app.tick(), "an idle tick must not ask for a repaint");
}

#[test]
fn a_running_shell_does_not_ask_for_a_repaint() {
    let mut app = App::new("test");
    start_background(&mut app, "sleep 30");
    for _ in 0..5 {
        assert!(
            !app.tick(),
            "a shell still running changes nothing, so the frame stays"
        );
    }
}

#[test]
fn reaping_a_finished_shell_reports_the_change_once() {
    let mut app = App::new("test");
    let id = start_background(&mut app, "true");

    // The child needs a moment to exit, and only `poll` observes it: each `tick`
    // both reaps and reports, so the first one that sees the exit is the change.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut reaped = false;
    while !reaped && std::time::Instant::now() < deadline {
        reaped = app.tick();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(reaped, "reaping a finished shell is a screen change");
    assert!(!app.tick(), "a second reap has nothing left to report");
}


