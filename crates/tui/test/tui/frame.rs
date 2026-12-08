use super::*;

#[test]
fn pointer_motion_and_key_release_do_not_repaint() {
    // The TUI repaints on any event, and `?1003h` mouse tracking reports every
    // pointer movement. A moving mouse therefore used to trigger a full
    // transcript relayout per motion event, which is unusable on a long session.
    let mut app = App::new("t");
    assert!(!app.event_changes_screen(&mouse(MouseEventKind::Moved, 5)));
    let mut released = key(KeyCode::Char('a'));
    released.kind = KeyEventKind::Release;
    assert!(!app.event_changes_screen(&Event::Key(released)));

    // Real presses, wheel scrolling, typing, and resizes still repaint.
    assert!(app.event_changes_screen(&mouse(MouseEventKind::Down(MouseButton::Left), 5)));
    assert!(app.event_changes_screen(&mouse(MouseEventKind::ScrollUp, 5)));
    assert!(app.event_changes_screen(&Event::Key(key(KeyCode::Char('a')))));
    assert!(app.event_changes_screen(&Event::Resize(80, 24)));

    // With capture released the terminal owns the mouse, so its events are moot.
    app.handle_key(ctrl(KeyCode::Char('g')));
    assert!(!app.mouse_capture());
    assert!(!app.event_changes_screen(&mouse(MouseEventKind::Down(MouseButton::Left), 5)));
}


#[test]
fn cached_layout_matches_uncached_rendering() {
    // The draw path memoizes each entry's wrapped lines. If the cache disagrees
    // with a fresh wrap the transcript would silently show stale text, so pin
    // the two against each other across the mutations that must invalidate.
    let mut app = App::new("t");
    app.apply(Update::User("hello".to_string()));
    app.apply(Update::Assistant("first answer".to_string()));
    app.apply(Update::Thinking("reasoning".to_string()));
    app.apply(Update::ToolCall {
        name: "write_file".to_string(),
        arguments: serde_json::json!({"path": "src/lib.rs", "content": "a\nb\n"}).to_string(),
    });

    let assert_matches = |app: &mut App, label: &str| {
        let show = app.shows_tool_output();
        let uncached = wrapped_lines(app.entries(), 40, show)
            .0
            .iter()
            .map(RenderedLine::text)
            .collect::<Vec<_>>();
        // The mutate-in-place path is what `draw` uses, so populate and read it
        // with the same function the renderer calls.
        let cached = cached_wrapped_lines(app.entries_mut(), 40, show)
            .0
            .iter()
            .map(RenderedLine::text)
            .collect::<Vec<_>>();
        assert_eq!(cached, uncached, "cached layout drifted after {label}");
    };

    assert_matches(&mut app, "initial render");

    app.apply(Update::AssistantDelta(" more".to_string()));
    assert_matches(&mut app, "streamed delta");

    app.handle_key(ctrl(KeyCode::Char('o')));
    assert_matches(&mut app, "tool output toggle");

    // Collapsing reasoning changes its single line, so it must invalidate too.
    let thinking = app
        .entries()
        .iter()
        .position(|entry| entry.role == Role::Thinking)
        .expect("a thinking entry");
    app.toggle_collapse(thinking);
    assert_matches(&mut app, "collapse toggle");

    // A resize changes the width, which is part of the cache key.
    assert_matches(&mut app, "resize");
}


#[test]
fn huge_tool_arguments_are_summarized_not_dumped() {
    // Tools without a compact view fall back to `name(args)`. Rebuilding and
    // clipping a 20 KiB argument blob every frame was the single most expensive
    // thing the renderer did, so the row is clipped once, when it is created.
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "no_compact_view".to_string(),
        arguments: "x".repeat(20_000),
    });

    let entry = &app.entries()[0];
    assert!(
        entry.text.chars().count() < 260,
        "row kept {} chars instead of the 240-char clip",
        entry.text.chars().count()
    );
    assert!(entry.text.starts_with("no_compact_view(xxx"), "{}", entry.text);
    // Clipped inside the parentheses, before the closing one.
    assert!(entry.text.ends_with("…)"), "{}", entry.text);

    // Small arguments are still shown in full.
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "read_file".to_string(),
        arguments: r#"{"path":"x"}"#.to_string(),
    });
    assert_eq!(app.entries()[0].text, r#"read_file({"path":"x"})"#);
}


#[test]
fn mouse_capture_enable_and_disable_are_symmetric() {
    // The enable path no longer comes from crossterm's `EnableMouseCapture`, so
    // pin that the modes it turns on are exactly the modes `restore_sequence`
    // and `mouse_capture_sequence(_, false)` turn back off. A mode left enabled
    // leaks mouse reports into the cooked shell after the TUI exits.
    let mut enable = Vec::new();
    crate::terminal::mouse_capture_sequence(&mut enable, true).unwrap();
    let enable = String::from_utf8_lossy(&enable).to_string();

    let mut disable = Vec::new();
    crate::terminal::mouse_capture_sequence(&mut disable, false).unwrap();
    let disable = String::from_utf8_lossy(&disable).to_string();

    let mut restore = Vec::new();
    crate::terminal::restore_sequence(&mut restore);
    let restore = String::from_utf8_lossy(&restore).to_string();

    for mode in ["1000", "1002", "1006"] {
        assert!(enable.contains(&format!("\x1b[?{mode}h")), "{enable:?}");
        assert!(disable.contains(&format!("\x1b[?{mode}l")), "{disable:?}");
        assert!(restore.contains(&format!("\x1b[?{mode}l")), "{restore:?}");
    }
}


#[test]
fn permission_prompt_owns_the_keyboard_until_answered() {
    let mut app = App::new("t");
    app.show_permission("write_file", "write src/main.rs");
    assert!(app.has_overlay());
    assert_eq!(app.permission_prompt().unwrap().tool, "write_file");
    assert_eq!(app.permission_prompt().unwrap().summary, "write src/main.rs");

    // An unrelated key must not dismiss the prompt or reach the input.
    assert_eq!(app.handle_key(key(KeyCode::Char('x'))), None);
    assert!(app.permission_prompt().is_some());

    assert_eq!(
        app.handle_key(key(KeyCode::Char('a'))),
        Some(Action::Permission(permissions::Approval::Session))
    );
    assert!(app.permission_prompt().is_none());
    assert!(!app.has_overlay());
}


#[test]
fn permission_prompt_denies_with_escape() {
    let mut app = App::new("t");
    app.show_permission("bash", "command rm -rf target");
    assert_eq!(
        app.handle_key(key(KeyCode::Esc)),
        Some(Action::Permission(permissions::Approval::Deny))
    );
}


#[test]
fn set_busy_clears_a_stale_permission_prompt() {
    let mut app = App::new("t");
    app.show_permission("bash", "command cargo test");
    app.set_busy(false);
    assert!(app.permission_prompt().is_none());
}


