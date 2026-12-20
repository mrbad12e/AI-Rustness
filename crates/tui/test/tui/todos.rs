use super::*;

#[test]
fn todos_from_json_parses_the_snapshot() {
    let parsed = todos(&[("855b19206eb7a248", "write the panel", false)]);
    assert_eq!(parsed.total, 1);
    assert_eq!(parsed.active, 1);
    assert_eq!(parsed.completed, 0);
    assert_eq!(parsed.items[0].id, "855b19206eb7a248");
    assert_eq!(parsed.items[0].title, "write the panel");
    assert!(!parsed.items[0].completed);
}

#[test]
fn todos_from_json_reads_owner_groups_and_main_owner() {
    let raw = r#"{"items":[
        {"id":"aaaaaaaaaaaaaaaa","title":"leader step","completed":false,"owner":"s1","owner_label":"leader"},
        {"id":"bbbbbbbbbbbbbbbb","title":"explorer step","completed":true,"owner":"s2","owner_label":"explorer"}
    ],"total":2,"active":1,"completed":1,"main_owner":"s1"}"#;
    let parsed = Todos::from_json(raw).expect("snapshot parses");
    assert_eq!(parsed.main_owner.as_deref(), Some("s1"));
    assert_eq!(parsed.items[0].owner, "s1");
    assert_eq!(parsed.items[0].owner_label, "leader");
    assert_eq!(parsed.items[1].owner, "s2");
    // The gauge is the presented session's list, not the combination.
    assert_eq!(parsed.main_done_of(), Some((0, 1)));
    assert_eq!(parsed.done_of(), Some((1, 2)));
}

#[test]
fn todos_from_json_rejects_malformed_input() {
    // A version skew must not look like an empty list, which would read as
    // "the model has no plan".
    assert!(Todos::from_json("not json").is_none());
    assert!(Todos::from_json("{}").is_none());
    assert!(Todos::from_json(r#"{"items":[{"id":"x"}]}"#).is_none());
}

#[test]
fn esc_still_interrupts_while_a_todo_list_is_visible() {
    // The pane is ambient, not modal: Esc must reach the turn.
    let mut app = App::new("t");
    app.apply(Update::Todos(todos(&[("aaaa1111", "first task", false)])));
    assert!(app.todos_panel());

    app.set_busy(true);
    assert_eq!(app.handle_key(key(KeyCode::Esc)), Some(Action::Interrupt));
}

#[test]
fn todo_pane_appears_with_a_plan_and_disappears_without() {
    let mut app = App::new("t");
    assert!(!app.todos_panel());
    app.apply(Update::Todos(todos(&[("aaaa1111", "first task", false)])));
    assert!(app.todos_panel());
    app.apply(Update::Todos(Todos::default()));
    assert!(!app.todos_panel());
}

#[test]
fn removed_control_keys_are_inert_and_do_not_swallow_input() {
    let mut app = App::new("t");
    app.set_input("hello");
    for removed in [
        ctrl(KeyCode::Char('t')),
        ctrl(KeyCode::Char('s')),
        ctrl(KeyCode::Char('k')),
        key(KeyCode::F(4)),
        ctrl(KeyCode::Char('`')),
        ctrl(KeyCode::Char('n')),
    ] {
        assert_eq!(app.handle_key(removed), None);
    }
    assert_eq!(app.input(), "hello");
}

#[test]
fn todo_pane_draws_items_titles_and_progress_beside_the_transcript() {
    let mut app = App::new("t");
    app.apply(Update::Todos(todos(&[
        ("aaaa1111", "done task", true),
        ("bbbb2222", "open task", false),
    ])));

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 100, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    assert!(rendered.contains("TODOs 1/2"), "{rendered}");
    // Pane content is 31 columns, so the bar shrinks to 19 while the count and
    // percentage still fit (the old fixed 20-column bar was clipped mid-count).
    assert!(
        rendered.contains("[##########---------] 1/2 (50%)"),
        "{rendered}"
    );
    assert!(rendered.contains("☑ done task"), "{rendered}");
    assert!(rendered.contains("☐ open task"), "{rendered}");
    // The short handle is model-facing (`todo_toggle` takes it), not something
    // a human reads in the pane.
    assert!(!rendered.contains("aaaa1111"), "no id column: {rendered}");

    // 100 columns: pane 33, body 66, so the separator sits at column 66 and the
    // pane starts at 68. `MoveTo` is 1-based, hence 67/69.
    assert!(
        rendered.contains("\x1b[2;67H"),
        "separator column: {rendered}"
    );
    assert!(rendered.contains("\x1b[2;69H"), "pane column: {rendered}");
    assert!(!rendered.contains("Ctrl-K/Esc close"), "{rendered}");
}

#[test]
fn todo_pane_draws_items_in_queue_order() {
    let mut app = App::new("t");
    app.apply(Update::Todos(todos(&[
        // Snapshots arrive newest-first from the TODO store; the pane reverses
        // them so the queue head (the oldest pending item) is shown first.
        ("bbbb2222", "second queued task", false),
        ("aaaa1111", "first queued task", false),
    ])));

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    let first = rendered.find("first queued task").expect("first task");
    let second = rendered.find("second queued task").expect("second task");
    assert!(first < second, "TODOs must be FIFO, not LIFO: {rendered}");
}

#[test]
fn todo_gauge_leads_the_status_line_and_survives_narrow_terminals() {
    let mut app = App::new("t");
    app.apply(Update::Todos(todos(&[
        ("aaaa1111", "done task", true),
        ("bbbb2222", "open task", false),
    ])));

    // Below the split breakpoint the pane is skipped, but the gauge remains and
    // sits before the mode flags so it is never the part that gets clipped.
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 60, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    let gauge = rendered.find("todos 1/2").expect("gauge must be visible");
    let modes = rendered.find("thinking:ON").expect("mode flags");
    assert!(gauge < modes, "{rendered}");
    assert!(
        !rendered.contains("done task"),
        "pane must be skipped: {rendered}"
    );

    // The gauge stays visible regardless of pane state: progress is reported
    // whenever the model has a list. At 120 columns the pane itself is drawn,
    // so its items appear; the gauge still leads the line.
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("todos 1/2"), "{rendered}");
    assert!(
        rendered.contains("done task"),
        "pane drawn at 120 columns: {rendered}"
    );
}

#[test]
fn the_todo_pane_is_not_an_overlay() {
    let mut app = App::new("t");
    assert!(!app.has_overlay());
    app.apply(Update::Todos(todos(&[("aaaa1111", "task", false)])));
    assert!(app.todos_panel());
    // Click-to-collapse and the other has_overlay-gated behaviours must keep
    // working while the model has a plan.
    assert!(!app.has_overlay());
}

#[test]
fn busy_status_line_offers_ctrl_b_and_esc() {
    let mut app = App::new("t");
    app.set_busy(true);
    let screen = draw_screen(&mut app, 120, 24);
    // Both escapes from a long call: Ctrl-B keeps the work, Esc ends the turn.
    assert!(screen.contains("Ctrl-B background"), "{screen}");
    assert!(screen.contains("Esc interrupt"), "{screen}");
    assert!(!screen.contains("Esc back"), "{screen}");
    assert!(
        !screen.contains("Esc stop"),
        "old wording must be gone: {screen}"
    );
}

#[test]
fn a_focused_subagent_shows_esc_back_without_a_second_esc_hint() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        0,
        "",
    )));
    app.set_busy(true);
    app.toggle_focus("child-1");
    let screen = draw_screen(&mut app, 120, 24);
    assert!(screen.contains("Esc back"), "{screen}");
    assert!(
        !screen.contains("Esc to interrupt"),
        "Esc goes back in this state: {screen}"
    );
}

#[test]
fn opening_a_picker_keeps_the_todo_pane() {
    let mut app = App::new("t");
    app.apply(Update::Todos(todos(&[("aaaa1111", "task", false)])));
    assert!(app.todos_panel());

    app.open_sessions(Vec::new());
    assert!(app.has_overlay());
    // The picker floats over the docked pane; it does not destroy its state.
    assert!(app.todos_panel());
}

#[test]
fn todo_pane_has_no_selection_marker() {
    let mut app = App::new("t");
    app.apply(Update::Todos(todos(&[
        ("aaaa1111", "first", false),
        ("bbbb2222", "second", false),
    ])));

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 100, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(
        !rendered.contains("▸ ☐ second"),
        "the TODO pane is read-only: {rendered}"
    );
    assert!(rendered.contains("☐ second"), "{rendered}");
}
