use super::*;

#[test]
fn a_repeated_info_block_replaces_the_previous_one() {
    // `/mcp search a`, `/mcp search b`: the second report takes the first one's
    // place instead of stacking an equally tall copy below it.
    let mut app = App::new("t");
    app.apply(Update::InfoBlock(
        "Active MCP servers matching 'a':\n  one".to_string(),
    ));
    app.apply(Update::InfoBlock(
        "Active MCP servers matching 'b':\n  two".to_string(),
    ));
    let transcript = rendered(&app);
    assert!(transcript.contains("matching 'b'"), "{transcript}");
    assert!(transcript.contains("two"), "{transcript}");
    assert!(
        !transcript.contains("matching 'a'"),
        "the previous report must be gone: {transcript}"
    );
    assert_eq!(app.entries().len(), 1, "one block, not two: {transcript}");

    // Once something else was written after the block it is part of the
    // conversation, so a later report is appended instead of deleting it.
    app.apply(Update::Info("unrelated".to_string()));
    app.apply(Update::InfoBlock(
        "Active MCP servers matching 'c':".to_string(),
    ));
    let transcript = rendered(&app);
    assert!(transcript.contains("matching 'b'"), "{transcript}");
    assert!(transcript.contains("matching 'c'"), "{transcript}");
    assert_eq!(app.entries().len(), 3, "{transcript}");
}

#[test]
fn mouse_wheel_scrolls_the_transcript() {
    let mut app = App::new("test");
    app.handle_event(mouse(MouseEventKind::ScrollUp, 5));
    assert_eq!(app.scroll(), 3);
    app.handle_event(mouse(MouseEventKind::ScrollDown, 5));
    assert_eq!(app.scroll(), 0);
}

#[test]
fn clicking_a_scrolled_row_toggles_the_visible_thinking_entry() {
    let mut app = App::new("test");
    for index in 0..20 {
        app.apply(Update::Thinking(format!("thinking {index}")));
    }

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 40, 10).unwrap();
    app.scroll_up(5);
    draw(&mut buffer, &mut app, 40, 10).unwrap();

    let visible_entry = app.row_to_entry[0];
    assert_eq!(
        app.handle_event(mouse(MouseEventKind::Down(MouseButton::Left), 1)),
        Some(Action::ToggleCollapse(visible_entry))
    );
}

/// A compacted entry renders a placeholder while collapsed, and expands to
/// show its summary and the raw folded rows.
#[test]
fn a_compacted_entry_renders_a_placeholder_and_expands_to_the_summary() {
    let mut app = App::new("test");
    app.push_compacted(
        12,
        "Summary of the compacted context:\nThe user asked about the parser.\n\
         USER: old question\nASSISTANT: old answer\n",
    );

    let drawn = rendered(&app);
    assert!(
        drawn.contains("12 messages compacted — Ctrl-] expand"),
        "placeholder missing: {drawn}"
    );
    assert!(
        !drawn.contains("Summary of the compacted context"),
        "{drawn}"
    );
    assert!(!drawn.contains("old question"), "{drawn}");

    app.toggle_collapse(0);

    let drawn = rendered(&app);
    assert!(
        !drawn.contains("12 messages compacted — Ctrl-] expand"),
        "placeholder still visible after expand: {drawn}"
    );
    assert!(
        drawn.contains("Summary of the compacted context"),
        "{drawn}"
    );
    assert!(drawn.contains("old question"), "{drawn}");
}

/// A click on a compacted row resolves through `row_to_entry` to
/// `Action::ToggleCollapse(index)`, mirroring the thinking-entry click test.
#[test]
fn clicking_a_compacted_row_toggles_it() {
    let mut app = App::new("test");
    app.push_compacted(3, "Summary:\nUSER: hi\n");

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 40, 10).unwrap();

    let visible_entry = app.row_to_entry[0];
    assert_eq!(
        app.handle_event(mouse(MouseEventKind::Down(MouseButton::Left), 1)),
        Some(Action::ToggleCollapse(visible_entry))
    );
}

#[test]
fn clicking_the_todos_pane_title_collapses_and_expands_it() {
    let mut app = App::new("t");
    let snapshot = r#"{"items":[
        {"id":"aaaa1111","title":"first step","completed":false},
        {"id":"bbbb2222","title":"second step","completed":false}
    ],"total":2,"active":2,"completed":0}"#;
    app.apply(Update::Todos(
        Todos::from_json(snapshot).expect("todos snapshot"),
    ));

    let screen = draw_screen(&mut app, 100, 24);
    assert!(screen.contains("first step"), "{screen}");
    let (x, top) = app
        .panel_layout()
        .sections
        .iter()
        .find(|section| section.section == crate::app::PanelSection::Todos)
        .map(|section| (app.panel_layout().x, section.top))
        .expect("todos section must be drawn");

    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: (x + 1) as u16,
        row: top as u16,
        modifiers: KeyModifiers::NONE,
    }));
    assert!(app.todos_pane_collapsed());

    let screen = draw_screen(&mut app, 100, 24);
    assert!(screen.contains("TODOs 0/2"), "{screen}");
    assert!(
        !screen.contains("first step"),
        "collapsed must hide items: {screen}"
    );

    // The same title row expands it again.
    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: (x + 1) as u16,
        row: top as u16,
        modifiers: KeyModifiers::NONE,
    }));
    assert!(!app.todos_pane_collapsed());
    let screen = draw_screen(&mut app, 100, 24);
    assert!(screen.contains("first step"), "{screen}");
}

#[test]
fn mouse_wheel_over_the_pane_scrolls_its_list_not_the_transcript() {
    let mut app = App::new("t");
    let items = (0..20)
        .rev()
        .map(|index| format!(r#"{{"id":"id{index:08}","title":"task {index}","completed":false}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let snapshot = format!(r#"{{"items":[{items}],"total":20,"active":20,"completed":0}}"#);
    app.apply(Update::Todos(
        Todos::from_json(&snapshot).expect("todos snapshot"),
    ));

    let screen = draw_screen(&mut app, 100, 14);
    assert!(screen.contains("task 0"), "{screen}");
    let x = app.panel_layout().x;

    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: (x + 1) as u16,
        row: 4,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(app.scroll(), 0, "the transcript must keep its position");
    let screen = draw_screen(&mut app, 100, 14);
    assert!(
        !screen.contains("task 0") || screen.contains("more"),
        "scrolled pane must not still start at the first item: {screen}"
    );
    assert!(screen.contains("task 3"), "{screen}");

    // The wheel left of the pane still scrolls the transcript, not the pane.
    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 0,
        row: 4,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(app.scroll(), 3);
    assert_eq!(
        app.panel_scroll(crate::app::PanelSection::Todos),
        3,
        "the transcript wheel must not move the pane"
    );
}

#[test]
fn clicking_a_thinking_row_in_a_focused_child_collapses_it() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        1,
        "read_file: src/lib.rs",
    )));
    app.apply(Update::Thinking("child reasoning".to_string()));
    app.apply(Update::SubagentFinished {
        id: "child-1".to_string(),
        steps: 1,
        stopped: None,
    });
    app.toggle_focus("child-1");

    let screen = draw_screen(&mut app, 120, 24);
    assert!(screen.contains("child reasoning"), "{screen}");
    let row = (1..24)
        .find(|row| {
            app.row_to_entry
                .get(*row as usize - 1)
                .and_then(|index| app.transcript_entry(*index))
                .is_some_and(|entry| entry.role == Role::Thinking)
        })
        .expect("the child's thinking row must be on screen");

    let action = app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row,
        modifiers: KeyModifiers::NONE,
    }));
    let Some(Action::ToggleCollapse(index)) = action else {
        panic!("clicking a child thinking row must toggle it, got {action:?}");
    };
    app.toggle_collapse(index);

    let screen = draw_screen(&mut app, 120, 24);
    assert!(screen.contains("thinking collapsed"), "{screen}");
    assert!(!screen.contains("child reasoning"), "{screen}");
}

#[test]
fn collapsed_thinking_entries_show_a_placeholder() {
    let mut app = App::new("test");
    app.apply(Update::Thinking("secret reasoning".to_string()));
    app.toggle_collapse(0);

    let rendered = rendered(&app);
    assert!(rendered.contains("thinking collapsed"), "{}", rendered);
    assert!(!rendered.contains("secret reasoning"), "{}", rendered);
}
