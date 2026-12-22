use super::*;

#[test]
fn split_column_gives_the_lone_section_everything() {
    // A single shown section takes the whole column (historical behaviour).
    let (todo, subagent, _) = crate::render::split_column(
        [
            (false, 0, 0, false),
            (true, 2, 10, false),
            (false, 0, 0, false),
        ],
        12,
    );
    assert_eq!((todo, subagent), (12, 0));
}

#[test]
fn split_column_charges_a_divider_inside_the_budget() {
    // Two shown sections: each expanded section gets its min plus a divider,
    // and the divider comes out of pane_rows.
    let (todo, subagent, _) = crate::render::split_column(
        [
            (true, 3, 10, false),
            (true, 2, 10, false),
            (false, 0, 0, false),
        ],
        10,
    );
    // sub-agents first: min 3, no divider. TODOs: min 2 + divider 1 = 3.
    // remaining = 10 - 3 - 3 = 4, split evenly → each expanded gets 2 more.
    assert_eq!(subagent, 3 + 2);
    assert_eq!(todo, 2 + 2);
    // 5 + 3 + 1 divider = 9 <= 10.
    assert!(subagent + todo + 1 <= 10);
}

#[test]
fn split_column_drops_a_section_that_cannot_get_its_min_plus_divider() {
    // TODOs need min 2 + divider 1 = 3 but only 2 rows remain after sub-agents.
    let (todo, subagent, _) = crate::render::split_column(
        [
            (true, 3, 10, false),
            (true, 2, 10, false),
            (false, 0, 0, false),
        ],
        5,
    );
    // sub-agents: divider 0 + min 3 = 3, remaining 2. TODOs: divider 1 + min 2 = 3 > 2 → dropped.
    // With only sub-agents shown it is the lone-section branch, so it gets all 5 rows.
    assert_eq!(subagent, 5);
    assert_eq!(todo, 0);
}

#[test]
fn split_column_second_section_falls_back_when_first_took_the_min() {
    // With pane_rows exactly enough for sub-agents' min but not TODOs' min+divider.
    let (todo, subagent, _) = crate::render::split_column(
        [
            (true, 3, 100, false),
            (true, 2, 100, false),
            (false, 0, 0, false),
        ],
        6,
    );
    // sub-agents: divider 0 + min 3 = 3, remaining 3. TODOs: divider 1 + min 2 = 3 → fits.
    // shown.len() == 2, rows = [3, 2], surplus = 6 - 3 - 3 = 0. subagent 3, todo 2.
    assert_eq!(subagent, 3);
    assert_eq!(todo, 2);
    assert!(subagent + todo + 1 <= 6);
}

#[test]
fn split_column_splits_leftover_evenly_among_expanded_sections() {
    // Two expanded sections with plenty of rows: leftover splits evenly.
    let (todo, subagent, _) = crate::render::split_column(
        [
            (true, 3, 100, false),
            (true, 2, 100, false),
            (false, 0, 0, false),
        ],
        20,
    );
    // sub-agents: 3 (min), TODOs: 2 + 1 divider = 3, remaining = 20 - 3 - 3 = 14.
    // Even split: 7 each → subagent 10, todo 9.
    assert_eq!(subagent, 10);
    assert_eq!(todo, 9);
    assert!(subagent + todo + 1 <= 20);
}

#[test]
fn split_column_keeps_collapsed_sections_at_their_title_row() {
    // A collapsed section stays at min (1) and is not in the leftover split.
    let (todo, subagent, _) = crate::render::split_column(
        [
            (true, 3, 100, false),
            (true, 1, 100, true),
            (false, 0, 0, false),
        ],
        20,
    );
    // sub-agents: min 3, TODOs collapsed: min 1 + divider 1 = 2, remaining = 20 - 3 - 2 = 15.
    // Only sub-agents expanded → gets all 15 → subagent 18, todo 1.
    assert_eq!(subagent, 18);
    assert_eq!(todo, 1);
}

#[test]
fn newest_subagent_row_is_highlighted() {
    let mut app = App::new("t");
    app.apply(Update::SubagentStarted(subagent_row(
        "child-1",
        "explorer",
        SubagentStatus::Running,
        1,
        "first",
    )));
    app.apply(Update::SubagentStarted(subagent_row(
        "child-2",
        "scout",
        SubagentStatus::Running,
        2,
        "second",
    )));

    let screen = draw_screen(&mut app, 120, 24);
    let explorer_pos = screen.find("explorer").unwrap();
    let scout_pos = screen.find("scout").unwrap();
    assert!(
        explorer_pos < scout_pos,
        "newest row must be drawn last: {screen}"
    );
}
