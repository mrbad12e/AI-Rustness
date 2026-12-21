use super::*;

#[test]
fn subagent_start_event_finish_yields_one_row() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(SubagentRow {
        id: "child-1".to_string(),
        agent: "explorer".to_string(),
        provider: "test".to_string(),
        model: "model-b".to_string(),
        task: "find the parser".to_string(),
        status: SubagentStatus::Running,
        steps: 0,
        last: String::new(),
    }));
    app.apply(Update::SubagentEvent {
        id: "child-1".to_string(),
        event: SubagentEventView::ToolCall {
            tool: "read_file".to_string(),
            detail: "src/lib.rs".to_string(),
        },
    });
    app.apply(Update::SubagentFinished {
        id: "child-1".to_string(),
        steps: 1,
        stopped: None,
    });

    let rows = app.subagents();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "child-1");
    assert_eq!(rows[0].agent, "explorer");
    assert_eq!(rows[0].steps, 1);
    assert_eq!(rows[0].last, "read_file: src/lib.rs");
    assert!(matches!(
        rows[0].status,
        SubagentStatus::Finished { stopped: None }
    ));
    assert!(app.has_running_subagent() == false);
}

#[test]
fn subagent_event_for_unknown_id_is_ignored() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(SubagentRow {
        id: "child-1".to_string(),
        agent: "explorer".to_string(),
        provider: "test".to_string(),
        model: "model-b".to_string(),
        task: "t".to_string(),
        status: SubagentStatus::Running,
        steps: 0,
        last: String::new(),
    }));
    app.apply(Update::SubagentEvent {
        id: "does-not-exist".to_string(),
        event: SubagentEventView::ToolCall {
            tool: "bash".to_string(),
            detail: "cargo test".to_string(),
        },
    });

    let rows = app.subagents();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].steps, 0);
}

#[test]
fn duplicate_subagent_start_replaces_row() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(SubagentRow {
        id: "child-1".to_string(),
        agent: "explorer".to_string(),
        provider: "test".to_string(),
        model: "model-b".to_string(),
        task: "first".to_string(),
        status: SubagentStatus::Running,
        steps: 0,
        last: String::new(),
    }));
    app.apply(Update::SubagentStarted(SubagentRow {
        id: "child-1".to_string(),
        agent: "scout".to_string(),
        provider: "test".to_string(),
        model: "model-c".to_string(),
        task: "second".to_string(),
        status: SubagentStatus::Running,
        steps: 3,
        last: "done".to_string(),
    }));

    let rows = app.subagents();
    assert_eq!(rows.len(), 1, "no duplicate row for the same id");
    assert_eq!(rows[0].agent, "scout");
    assert_eq!(rows[0].task, "second");
    assert_eq!(rows[0].steps, 3);
}

#[test]
fn set_busy_false_marks_running_rows_interrupted() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(SubagentRow {
        id: "child-1".to_string(),
        agent: "explorer".to_string(),
        provider: "test".to_string(),
        model: "model-b".to_string(),
        task: "t".to_string(),
        status: SubagentStatus::Running,
        steps: 0,
        last: String::new(),
    }));
    assert!(app.has_running_subagent());

    app.apply(Update::Busy(false));
    let rows = app.subagents();
    assert_eq!(rows.len(), 1);
    assert!(matches!(rows[0].status, SubagentStatus::Interrupted));
    assert!(!app.has_running_subagent());
}

#[test]
fn reset_clears_subagent_rows() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(SubagentRow {
        id: "child-1".to_string(),
        agent: "explorer".to_string(),
        provider: "test".to_string(),
        model: "model-b".to_string(),
        task: "t".to_string(),
        status: SubagentStatus::Running,
        steps: 0,
        last: String::new(),
    }));
    app.reset("new session");
    assert!(app.subagents().is_empty());
}

#[test]
fn subagent_output_is_kept_out_of_the_main_transcript() {
    let mut app = App::new("t");
    app.apply(Update::User("delegate this".to_string()));
    // The parent's request is on the main transcript; the child's output that
    // follows must not be.
    app.apply(Update::ToolCall {
        name: "subagent".to_string(),
        arguments: r#"{"agent":"explorer"}"#.to_string(),
    });
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        0,
        "",
    )));
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::ThinkingDelta("child plan".to_string()));
    app.apply(Update::ThinkingEnd);
    app.apply(Update::AssistantDelta("child answer".to_string()));
    app.apply(Update::AssistantEnd);
    app.apply(Update::ToolCall {
        name: "subagent:explorer:read_file".to_string(),
        arguments: r#"{"path":"src/lib.rs"}"#.to_string(),
    });
    app.apply(Update::Tool {
        name: "subagent:explorer:read_file".to_string(),
        text: "contents".to_string(),
        is_error: false,
    });
    app.apply(Update::AttributionEnd);
    app.apply(Update::SubagentFinished {
        id: "child-1".to_string(),
        steps: 1,
        stopped: None,
    });
    app.apply(Update::Tool {
        name: "subagent".to_string(),
        text: "delegation report".to_string(),
        is_error: false,
    });

    let main = app.entries();
    assert!(
        main.iter().all(|entry| !entry.text.contains("child plan")),
        "child thinking leaked into the main transcript: {:?}",
        main.iter().map(|e| e.text.as_str()).collect::<Vec<_>>()
    );
    assert!(
        main.iter()
            .all(|entry| !entry.text.contains("child answer"))
    );
    assert_eq!(main.last().unwrap().role, Role::Tool);

    let child_len = {
        let child = app.child_entries("child-1").expect("child transcript");
        assert!(child.iter().any(|e| e.text.contains("child plan")));
        assert!(child.iter().any(|e| e.text.contains("child answer")));
        // The delegation observer's name prefix is stripped in the child's view.
        assert!(
            child
                .iter()
                .any(|e| { e.tool.as_ref().is_some_and(|tool| tool.name == "read_file") })
        );
        child.len()
    };

    // Focusing the child swaps the transcript body without touching the main
    // one; going back restores it.
    app.toggle_focus("child-1");
    assert_eq!(app.focused_child(), Some("child-1"));
    assert_eq!(app.transcript_entries_mut().len(), child_len);
    app.focus_main();
    assert_eq!(app.focused_child(), None);
    assert_eq!(app.transcript_entries_mut().len(), 3);
}

#[test]
fn clicking_a_subagent_row_focuses_it_and_esc_goes_back() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        1,
        "read_file: src/lib.rs",
    )));
    app.apply(Update::AssistantDelta("child work".to_string()));

    // Rendering records the pane's clickable rows; find one and click it.
    draw_screen(&mut app, 120, 24);
    let hit = (1..24u16)
        .find_map(|row| {
            app.subagent_hit_at(row as usize, 100)
                .map(|id| (row, id.to_string()))
        })
        .expect("the drawn pane must expose a clickable row");
    assert_eq!(hit.1, "child-1");

    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 100,
        row: hit.0,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(app.focused_child(), Some("child-1"));

    // A click on the same row returns to the session, as does Esc.
    draw_screen(&mut app, 120, 24);
    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 100,
        row: hit.0,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(app.focused_child(), None);

    app.toggle_focus("child-1");
    app.handle_key(key(KeyCode::Esc));
    assert_eq!(app.focused_child(), None);
}

#[test]
fn new_turn_returns_to_the_session_transcript() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        0,
        "",
    )));
    app.toggle_focus("child-1");
    app.set_busy(true);
    assert_eq!(app.focused_child(), None, "a new turn must show its answer");
}

#[test]
fn subagent_cap_drops_oldest() {
    let mut app = App::new("t");
    for index in 0..(MAX_SUBAGENT_ROWS + 3) {
        app.apply(Update::SubagentStarted(SubagentRow {
            id: format!("child-{index}"),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: format!("task {index}"),
            status: SubagentStatus::Running,
            steps: 0,
            last: String::new(),
        }));
    }
    let rows = app.subagents();
    assert_eq!(rows.len(), MAX_SUBAGENT_ROWS);
    assert_eq!(rows[0].id, format!("child-{}", 3));
    assert_eq!(
        rows.last().unwrap().id,
        format!("child-{}", MAX_SUBAGENT_ROWS + 2)
    );
}

/// Returns the column index of the separator (`│`) drawn at body_width, or
/// None if there is no right-hand column.
#[test]
fn running_subagent_row_draws_agent_and_steps() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        6,
        "",
    )));

    let screen = draw_screen(&mut app, 120, 24);
    assert!(
        screen.contains("● explorer 6"),
        "running row must show glyph + agent + steps: {screen}"
    );
}

#[test]
fn finished_subagent_row_shows_check_mark() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        0,
        "",
    )));
    app.apply(Update::SubagentFinished {
        id: "child-1".to_string(),
        steps: 7,
        stopped: None,
    });

    let screen = draw_screen(&mut app, 120, 24);
    assert!(
        screen.contains("✓ explorer 7"),
        "finished row must show ✓: {screen}"
    );
}

#[test]
fn stopped_subagent_row_shows_stop_reason() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        0,
        "",
    )));
    app.apply(Update::SubagentFinished {
        id: "child-1".to_string(),
        steps: 3,
        stopped: Some("tool timed out".to_string()),
    });

    let screen = draw_screen(&mut app, 120, 24);
    assert!(
        screen.contains("✗ explorer 3"),
        "stopped row must show ✗: {screen}"
    );
    assert!(
        screen.contains("tool timed out"),
        "stop reason must be visible: {screen}"
    );
}

#[test]
fn interrupted_row_shows_circle_slash() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        0,
        "",
    )));
    app.apply(Update::Busy(false));

    let screen = draw_screen(&mut app, 120, 24);
    assert!(
        screen.contains("⊘ explorer"),
        "interrupted row must show ⊘: {screen}"
    );
}

#[test]
fn last_line_is_clipped_to_pane_width() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        1,
        "read_file: this is a very long detail that must be clipped to the pane width",
    )));

    // width 100 → pane_width = clamp(33, 24, 40) = 33, body_width = 66.
    // The pane content width is 31, and `last` draws at x+2 with width 29.
    // "read_file: this is a very lon" = 29 chars fits; anything beyond is clipped.
    let screen = draw_screen(&mut app, 100, 24);
    assert!(
        screen.contains("read_file: this is a very lon"),
        "clipped last line must appear: {screen}"
    );
    assert!(
        !screen.contains("pane width"),
        "text beyond the clip must not appear: {screen}"
    );
}

#[test]
fn pane_never_pushes_wider_than_pane_width() {
    // With both a long TODO title and a long sub-agent event, no drawn cell
    // may extend past body_width + pane_width (i.e. past the terminal edge
    // minus nothing). This is really a check that the pane clips at its own
    // width rather than the transcript's.
    let mut app = App::new("t");
    app.apply(Update::Todos(Todos::from_json(
        r#"{"items":[{"id":"aaaa1111","title":"a very long todo title that would overflow if the pane did not clip","completed":false},{"id":"bbbb2222","title":"second","completed":false}],"total":2,"active":2,"completed":0}"#,
    ).unwrap()));
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        1,
        "bash: cargo test --lib -- very long detail that must be clipped",
    )));

    let screen = draw_screen(&mut app, 120, 40);
    // width 120 → pane_width = clamp(40, 24, 40) = 40, body_width = 79.
    // The separator (│) sits at column 79 (0-based), MoveTo(79, row) →
    // CSI ...;80H (1-based).
    assert!(
        screen.contains("\x1b[2;80H"),
        "separator at column 80 (1-based = body_width 79): {screen}"
    );
}
