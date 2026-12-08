use super::*;

#[test]
fn terminal_restore_disables_mouse_tracking() {
    // Ctrl-C used to leave any-motion mouse tracking on: every pointer move
    // then reached the cooked shell as `35;x;yM` noise.
    let mut buffer = Vec::new();
    crate::terminal::restore_sequence(&mut buffer);
    let sequence = String::from_utf8_lossy(&buffer);

    for mode in ["1000", "1002", "1003", "1015", "1006"] {
        assert!(
            sequence.contains(&format!("\x1b[?{mode}l")),
            "restore must disable mouse mode {mode}: {sequence:?}"
        );
    }
    assert!(
        sequence.contains("\x1b[?1049l"),
        "restore must leave the alternate screen: {sequence:?}"
    );
    #[cfg(not(windows))]
    assert!(
        sequence.contains("\x1b[<1u"),
        "restore must pop keyboard enhancement flags: {sequence:?}"
    );
}


#[test]
fn terminal_mouse_capture_can_be_released_and_restored() {
    let mut buffer = Vec::new();
    crate::terminal::mouse_capture_sequence(&mut buffer, false).unwrap();
    let sequence = String::from_utf8_lossy(&buffer);
    for mode in ["1000", "1002", "1003", "1015", "1006"] {
        assert!(
            sequence.contains(&format!("\x1b[?{mode}l")),
            "release must disable mouse mode {mode}: {sequence:?}"
        );
    }

    let mut buffer = Vec::new();
    crate::terminal::mouse_capture_sequence(&mut buffer, true).unwrap();
    let sequence = String::from_utf8_lossy(&buffer);
    for mode in ["1000", "1002", "1006"] {
        assert!(
            sequence.contains(&format!("\x1b[?{mode}h")),
            "restore must enable mouse mode {mode}: {sequence:?}"
        );
    }
    // Any-motion tracking (`?1003h`) is deliberately *not* requested: it reports
    // every pointer movement, and each such event used to force a full
    // transcript relayout, so moving the mouse pegged the UI on a long session.
    // Click-to-collapse and the wheel only need button events.
    assert!(
        !sequence.contains("\x1b[?1003h"),
        "mouse capture must not enable any-motion tracking: {sequence:?}"
    );
}


#[test]
fn ctrl_g_releases_mouse_capture_for_terminal_selection() {
    let mut app = App::new("t");
    for index in 0..40 {
        app.apply(Update::User(format!("line {index}")));
    }
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 10).unwrap();

    // With capture on, the wheel scrolls the transcript.
    assert_eq!(app.handle_event(mouse(MouseEventKind::ScrollUp, 5)), None);
    assert!(app.scroll() > 0);

    // Ctrl-G hands the mouse to the terminal; queued wheel events are ignored.
    assert_eq!(
        app.handle_key(ctrl(KeyCode::Char('g'))),
        Some(Action::ToggleMouseCapture)
    );
    assert!(!app.mouse_capture());
    let scroll_before = app.scroll();
    assert_eq!(app.handle_event(mouse(MouseEventKind::ScrollUp, 5)), None);
    assert_eq!(app.scroll(), scroll_before);

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 10).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("mouse:off"), "{rendered}");
    // With capture released the hint must advertise the ways back/home: the
    // command to re-arm and the bypass that needs neither.
    assert!(rendered.contains("/mouse on"), "{rendered}");
    assert!(rendered.contains("Shift+drag copy"), "{rendered}");

    // Ctrl-G restores TUI mouse handling.
    assert_eq!(
        app.handle_key(ctrl(KeyCode::Char('g'))),
        Some(Action::ToggleMouseCapture)
    );
    assert!(app.mouse_capture());

    // Capture on: the hint advertises the discoverable command instead of the
    // editor-colliding key it used to name alone.
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 10).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(!rendered.contains("mouse:off"), "{rendered}");
    assert!(rendered.contains("/mouse select"), "{rendered}");
}


