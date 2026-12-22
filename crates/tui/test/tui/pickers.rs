use super::*;

#[test]
fn ctrl_b_starts_a_background_shell_and_ctrl_d_kills_it() {
    let mut app = App::new("t");

    // Ctrl-B with no input opens the (empty) shells panel.
    app.handle_key(ctrl(KeyCode::Char('b')));
    assert!(app.shell_picker().is_some());
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 60, 12).unwrap();
    assert!(String::from_utf8_lossy(&buffer).contains("No background shells"));
    app.handle_key(key(KeyCode::Esc));
    assert!(app.shell_picker().is_none());

    // With input, Ctrl-B runs it in the background instead of submitting.
    app.set_input("sleep 5");
    assert_eq!(app.handle_key(ctrl(KeyCode::Char('b'))), None);
    assert_eq!(app.input(), "");
    assert_eq!(app.shells().shells().len(), 1);
    assert_eq!(app.running_shells(), 1);
    assert!(app.shell_picker().is_some());

    // With the panel closed the status line still shows the running count.
    app.handle_key(key(KeyCode::Esc));
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 60, 12).unwrap();
    assert!(String::from_utf8_lossy(&buffer).contains("1 shell running"));
    app.handle_key(ctrl(KeyCode::Char('b')));
    assert!(app.shell_picker().is_some());

    // Ctrl-D kills the selected shell.
    app.handle_key(ctrl(KeyCode::Char('d')));
    assert_eq!(app.running_shells(), 0);
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 60, 12).unwrap();
    let rendered = String::from_utf8_lossy(&buffer).to_string();
    assert!(rendered.contains("killed"));
    assert!(rendered.contains("sleep 5"));

    // Ctrl-B toggles the panel closed again.
    app.handle_key(ctrl(KeyCode::Char('b')));
    assert!(app.shell_picker().is_none());
}

#[test]
fn session_picker_navigates_and_selects() {
    let mut app = App::new("t");
    app.open_sessions(vec![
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
    ]);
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
fn model_picker_stays_compact_and_scrolls_large_catalogs() {
    let mut app = App::new("t");
    app.open_models(
        (0..20)
            .map(|index| SessionChoice {
                id: format!("model-{index}"),
                title: format!("model-{index}"),
                detail: String::new(),
            })
            .collect(),
    );

    let screen = draw_screen(&mut app, 80, 40);
    // A large provider catalog must not consume the whole transcript area.
    for index in 0..8 {
        assert!(screen.contains(&format!("model-{index}")), "{screen}");
    }
    assert!(
        !screen.contains("model-8"),
        "the picker should cap visible rows: {screen}"
    );

    // The cap only affects rendering; keyboard navigation still reaches later
    // entries and the selected row is brought into the compact viewport.
    for _ in 0..12 {
        app.handle_key(key(KeyCode::Down));
    }
    let screen = draw_screen(&mut app, 80, 40);
    assert!(
        screen.contains("model-12"),
        "selected model must remain visible: {screen}"
    );
    assert!(
        !screen.contains("model-0"),
        "off-screen rows should scroll away: {screen}"
    );
}

#[test]
fn effort_picker_selects_and_cancels() {
    let mut app = App::new("t");
    app.apply(Update::Effort {
        items: vec![
            SessionChoice {
                id: "default".into(),
                title: "Provider default".into(),
                detail: "".into(),
            },
            SessionChoice {
                id: "high".into(),
                title: "high".into(),
                detail: "".into(),
            },
        ],
        selected: 1,
    });
    assert_eq!(
        app.picker().map(|picker| picker.kind),
        Some(PickerKind::Effort)
    );
    assert_eq!(app.picker().map(|picker| picker.selected), Some(1));
    let screen = draw_screen(&mut app, 80, 20);
    assert!(screen.contains("Thinking effort"));
    assert!(screen.contains("high"));
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::PickEffort("high".into()))
    );
    app.handle_key(key(KeyCode::Esc));
    assert!(app.picker().is_none());
}

#[test]
fn rewind_picker_selects_a_message_seq() {
    let mut app = App::new("t");
    app.apply(Update::Rewind(vec![
        SessionChoice {
            id: "3".to_string(),
            title: "first question".to_string(),
            detail: "turn 1".to_string(),
        },
        SessionChoice {
            id: "7".to_string(),
            title: "second question".to_string(),
            detail: "turn 2".to_string(),
        },
    ]));
    assert_eq!(
        app.picker().map(|picker| picker.kind),
        Some(PickerKind::Rewind)
    );
    // The newest turn is selected first.
    assert_eq!(app.picker().map(|picker| picker.selected), Some(1));

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 80, 16).unwrap();
    assert!(String::from_utf8_lossy(&buffer).contains("Rewind"));

    assert_eq!(app.handle_key(key(KeyCode::Up)), None);
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::PickRewind(3))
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
