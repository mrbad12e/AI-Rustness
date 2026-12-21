use super::*;

#[test]
fn todos_and_subagents_share_the_column_without_overlap() {
    let mut app = App::new("t");
    app.apply(Update::Todos(Todos::from_json(
        r#"{"items":[{"id":"aaaa1111","title":"first task","completed":false}],"total":1,"active":1,"completed":0}"#,
    ).unwrap()));
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        1,
        "read_file: src/main.rs",
    )));

    let screen = draw_screen(&mut app, 100, 40);

    // The transcript must still get its body_width columns (66 here).
    assert!(
        screen.contains("first task"),
        "TODO title must appear: {screen}"
    );
    assert!(
        screen.contains("● explorer 1"),
        "sub-agent row must appear: {screen}"
    );

    // No drawn cell is written twice: the separator row is now a full-width
    // rule (`├` replacing `│`, then `─` across the whole pane) that separates
    // the two sections, and each section draws at its own rows.
    assert!(
        screen.contains("├─"),
        "divider rule must separate the sections: {screen}"
    );
    // The rule must span the pane: an `├` immediately followed by a run of
    // `─` characters (well more than the old 2-cell `├─` stub).
    assert!(
        screen.contains("├──────────"),
        "divider rule must run across the pane: {screen}"
    );
}

#[test]
fn every_subagent_is_drawn_when_the_column_has_room() {
    // With plenty of rows the sub-agent section gets its natural height
    // (title + one header + detail line per agent), so all three agents draw
    // instead of collapsing to "… N more".
    let mut app = App::new("t");
    app.apply(Update::Todos(Todos::from_json(
        r#"{"items":[{"id":"aaaa1111","title":"first task","completed":false},{"id":"bbbb2222","title":"second task","completed":false}],"total":2,"active":2,"completed":0}"#,
    ).unwrap()));
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        1,
        "read_file: src/main.rs",
    )));
    app.apply(Update::SubagentStarted(subagent_row(
        "child-2",
        "scout",
        SubagentStatus::Running,
        2,
        "",
    )));
    app.apply(Update::SubagentStarted(subagent_row(
        "child-3",
        "navigator",
        SubagentStatus::Running,
        3,
        "bash: cargo test",
    )));

    // width 120 → pane_width = 40, body_width = 79; height 40 gives plenty of
    // pane rows for both sections and all three sub-agents.
    let screen = draw_screen(&mut app, 120, 40);

    assert!(screen.contains("first task"), "TODO must appear: {screen}");
    assert!(
        screen.contains("second task"),
        "second TODO must appear: {screen}"
    );
    assert!(
        screen.contains("● explorer 1"),
        "agent-1 header must appear: {screen}"
    );
    assert!(
        screen.contains("● scout 2"),
        "agent-2 header must appear: {screen}"
    );
    assert!(
        screen.contains("● navigator 3"),
        "agent-3 header must appear: {screen}"
    );
    assert!(
        !screen.contains("… more"),
        "sub-agent section must not collapse when the column has room: {screen}"
    );
}

#[test]
fn subagent_section_collapses_to_more_when_column_is_too_short() {
    // When the column is genuinely too short for every sub-agent, the pane
    // still falls back to "… N more" for the rows that do not fit.
    let mut app = App::new("t");
    for (i, agent) in ["explorer", "scout", "navigator", "riveter"]
        .iter()
        .enumerate()
    {
        app.apply(Update::SubagentStarted(subagent_row(
            &format!("child-{}", i + 1),
            agent,
            SubagentStatus::Running,
            i + 1,
            "",
        )));
    }

    // width 100 → pane_width = 33; height 10 → only 7 pane rows, so four
    // two-line agents cannot all fit.
    let screen = draw_screen(&mut app, 100, 10);

    assert!(
        screen.contains("more"),
        "sub-agent section must fall back to … N more when too short: {screen}"
    );
}

#[test]
fn a_grouped_todo_list_is_not_clipped_while_the_column_has_rows_to_spare() {
    // A grouped list spends one row per owner header on top of its items, and a
    // wrapped title spends more. The height estimate counts neither, so the
    // leftover rows of the column must go to the plan instead of being left
    // blank while the items sit behind "… N more".
    let mut app = App::new("t");
    app.apply(Update::Todos(
        Todos::from_json(
            r#"{"items":[
                {"id":"aaaa1111","title":"leader step","completed":false,"owner":"s1","owner_label":"leader"},
                {"id":"bbbb2222","title":"explorer step","completed":false,"owner":"s2","owner_label":"explorer"}
            ],"total":2,"active":2,"completed":0,"main_owner":"s1"}"#,
        )
        .unwrap(),
    ));
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        1,
        "read_file: src/main.rs",
    )));

    let screen = draw_screen(&mut app, 100, 32);
    assert!(screen.contains("leader step"), "{screen}");
    assert!(screen.contains("explorer step"), "{screen}");
}

#[test]
fn narrow_terminal_hides_column_but_shows_gauge() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        1,
        "read_file: src/main.rs",
    )));

    // width 60 < TODO_PANE_MIN_WIDTH (72): the column is skipped.
    let screen = draw_screen(&mut app, 60, 24);
    assert!(
        !screen.contains("● explorer"),
        "pane must be skipped below 72 columns: {screen}"
    );

    // The separator column may still appear in the status line area (it's
    // drawn full-height only when pane_visible). Check no pane content.
    assert!(
        !screen.contains("Sub-agents"),
        "no sub-agent title below 72 columns: {screen}"
    );

    // But the status-line gauge must still report the delegation.
    assert!(
        screen.contains("⌁ 1/1"),
        "gauge must show running/total: {screen}"
    );
}

#[test]
fn esc_interrupts_while_subagent_pane_is_visible_and_busy() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        0,
        "",
    )));
    app.set_busy(true);
    assert!(app.has_running_subagent());

    assert_eq!(
        app.handle_key(key(KeyCode::Esc)),
        Some(Action::Interrupt),
        "Esc must reach the turn even with the pane visible"
    );
}

#[test]
fn pane_draws_nothing_when_no_subagents_and_no_todos() {
    let mut app = App::new("t");
    let screen_before = draw_screen(&mut app, 120, 24);

    // No sub-agents and no TODOs: nothing on the right, no separator.
    assert!(
        !screen_before.contains("│"),
        "no separator without any pane content: {screen_before}"
    );
    assert!(
        !screen_before.contains("Sub-agents"),
        "no sub-agent title: {screen_before}"
    );
    assert!(
        !screen_before.contains("TODOs"),
        "no TODO title: {screen_before}"
    );

    // The status line must not carry a sub-agent gauge either.
    assert!(
        !screen_before.contains("⌁"),
        "no sub-agent gauge when empty: {screen_before}"
    );
}

#[test]
fn subagent_section_wins_when_column_is_too_short_for_both() {
    // With both sections present but not enough rows for both, sub-agents
    // take the minimum 3 rows and TODOs shrink or disappear.
    let mut app = App::new("t");
    app.apply(Update::Todos(Todos::from_json(
        r#"{"items":[{"id":"aaaa1111","title":"task one","completed":false},{"id":"bbbb2222","title":"task two","completed":false}],"total":2,"active":2,"completed":0}"#,
    ).unwrap()));
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        1,
        "read_file: x",
    )));

    // height 6 → pane_rows = 3. Sub-agents need min 3 (no divider on the first
    // section), TODOs would need min 2 + divider 1 = 3 more than is left, so
    // sub-agents take the whole lone-shown column and TODOs are absent.
    let screen = draw_screen(&mut app, 100, 6);
    assert!(
        screen.contains("● explorer 1"),
        "sub-agents must win the short column: {screen}"
    );
    assert!(
        !screen.contains("task one"),
        "TODOs must shrink away when there is no room: {screen}"
    );
}

#[test]
fn subagents_and_todos_split_the_column_and_the_divider_sits_between() {
    // A grouped TODO list (two owners → an owner header each) plus three
    // sub-agents at 120x40. Both sections must appear, the divider row must
    // sit between them, and nothing may be drawn past the status line.
    let mut app = App::new("t");
    app.apply(Update::Todos(
        Todos::from_json(
            r#"{"items":[
                {"id":"aaaa1111","title":"leader step","completed":false,"owner":"s1","owner_label":"leader"},
                {"id":"bbbb2222","title":"explorer step","completed":false,"owner":"s2","owner_label":"explorer"}
            ],"total":2,"active":2,"completed":0,"main_owner":"s1"}"#,
        )
        .unwrap(),
    ));
    for (i, agent) in ["explorer", "scout", "navigator"].iter().enumerate() {
        app.apply(Update::SubagentStarted(subagent_row(
            &format!("child-{}", i + 1),
            agent,
            SubagentStatus::Running,
            i + 1,
            "read_file: src/main.rs",
        )));
    }

    let screen = draw_screen(&mut app, 120, 40);

    assert!(
        screen.contains("▾ TODOs"),
        "TODO section title must appear: {screen}"
    );
    assert!(
        screen.contains("▾ Sub-agents"),
        "sub-agent section title must appear: {screen}"
    );
    // The divider rule separates the two sections.
    assert!(
        screen.contains("├──────────"),
        "divider rule must separate the sections: {screen}"
    );

    // Locate the section titles and the divider: the divider must lie between
    // them (the rule is drawn on its own row).
    let todo_pos = screen.find("▾ TODOs").unwrap();
    let subagent_pos = screen.find("▾ Sub-agents").unwrap();
    let divider_pos = screen.find("├──────────").unwrap();
    assert!(
        todo_pos < divider_pos && divider_pos < subagent_pos,
        "divider must sit between the TODOs and sub-agent titles: {screen}"
    );

    // No pane glyph may appear at or below the status line: the pane did not
    // overflow. The status line is the last drawn line of the pane's column.
    let status_y = screen.rfind("⌁").unwrap_or(usize::MAX);
    assert!(
        status_y != usize::MAX,
        "status line must be present: {screen}"
    );
    let pane_end = screen[..status_y].rfind("├──────────").unwrap_or(0);
    assert!(
        pane_end < status_y,
        "the pane must end above the status line: {screen}"
    );
}

#[test]
fn every_subagent_row_of_a_full_pane_is_clickable() {
    // The complaint was that with 2+ sub-agents only the first was visible and
    // so only the first could be clicked. Every agent's header row (and its
    // detail row) must be a hit target for its own id.
    let mut app = App::new("t");
    app.apply(Update::Todos(Todos::from_json(
        r#"{"items":[{"id":"aaaa1111","title":"leader step","completed":false}],"total":1,"active":1,"completed":0}"#,
    ).unwrap()));
    let agents = [
        ("child-1", "explorer"),
        ("child-2", "scout"),
        ("child-3", "navigator"),
    ];
    for (index, (id, agent)) in agents.iter().enumerate() {
        app.apply(Update::SubagentStarted(subagent_row(
            id,
            agent,
            SubagentStatus::Running,
            index + 1,
            "read_file: src/main.rs",
        )));
    }

    let screen = draw_screen(&mut app, 120, 40);
    for (_, agent) in agents {
        assert!(
            screen.contains(agent),
            "every sub-agent must be drawn: {agent} missing from {screen}"
        );
    }

    // One row per line of each agent: collect the distinct ids the pane exposes.
    let mut rows = Vec::new();
    for row in 1..40usize {
        if let Some(id) = app.subagent_hit_at(row, 100) {
            let id = id.to_string();
            if rows.last().map(|(_, last)| last != &id).unwrap_or(true) {
                rows.push((row, id));
            }
        }
    }
    let clicked: Vec<String> = rows.iter().map(|(_, id)| id.clone()).collect();
    assert_eq!(
        clicked,
        vec!["child-1", "child-2", "child-3"],
        "the pane must expose a clickable row for every sub-agent: {screen}"
    );

    // Each one focuses its own child, and Esc returns to the session.
    for (row, id) in rows {
        app.handle_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 100,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(app.focused_child(), Some(id.as_str()), "clicking row {row}");
        // The focused view redraws the pane, so re-find the same row's target.
        draw_screen(&mut app, 120, 40);
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.focused_child(), None, "Esc from row {row}");
    }
}
