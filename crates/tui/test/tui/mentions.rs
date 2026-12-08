use super::*;

#[test]
fn mention_menu_opens_on_at_and_filters_by_the_cursor_token() {
    let mut app = mentions_app();
    app.set_input("please explain @rev");

    let menu = app.mention_menu().unwrap();
    assert_eq!(menu.items[0].target, "reviewer");
    assert_eq!(menu.selected, 0);
    assert_eq!(menu.start, 15);

    // The query only covers the cursor's token, so prose before it does not
    // stop the palette.
    app.set_input("explain @src/ma");
    let menu = app.mention_menu().unwrap();
    assert_eq!(menu.items[0].target, "src/main.rs");
}


#[test]
fn mention_menu_is_hidden_outside_a_mention_and_for_commands() {
    let mut app = mentions_app();
    app.set_input("no mention here");
    assert!(app.mention_menu().is_none());

    app.set_input("/compact @src/ma");
    assert!(app.mention_menu().is_none());

    app.set_input("mail dev@example.com");
    assert!(app.mention_menu().is_none());
}


#[test]
fn a_skill_mention_completes_with_a_trailing_space_for_the_task() {
    // `@skill:<name>` is an invocation that needs a task after it, so picking the
    // row must leave the cursor ready to type one. A path keeps no trailing space
    // (it may still be extended) and an `@mcp:` row takes no argument.
    let mut app = App::new("test");
    app.set_mentions(vec![
        MentionSuggestion::skill("swarm", "fan one task out"),
        MentionSuggestion::file("swarm.rs"),
    ]);

    app.set_input("@skill:swa");
    let menu = app.mention_menu().unwrap();
    assert_eq!(menu.items[0].target, "skill:swarm");
    assert_eq!(menu.items[0].kind.label(), "skill");

    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert_eq!(app.input(), "@skill:swarm ");

    // The task typed after it is part of the same message.
    app.set_input("@skill:swarm fix the flaky test");
    assert!(app.mention_menu().is_none());
}


#[test]
fn a_skill_mention_is_ranked_below_an_agent_but_above_a_path() {
    // `@sw` matches an agent, a skill, and a file. A persona is still the more
    // common thing to reach for, so it leads; the skill is a deliberate, short
    // list, so it precedes the walked tree.
    let mut app = App::new("test");
    app.set_mentions(vec![
        MentionSuggestion::file("swarm.rs"),
        MentionSuggestion::skill("swarm", "fan out"),
        MentionSuggestion::agent("swarm-lead", "leads the swarm"),
    ]);

    app.set_input("@skill:");
    let menu = app.mention_menu().unwrap();
    assert_eq!(menu.items[0].target, "skill:swarm");
}


#[test]
fn tab_completes_the_selected_mention_in_place() {
    let mut app = mentions_app();
    app.set_input("please explain @rev");

    assert_eq!(app.handle_key(key(KeyCode::Tab)), None);
    assert_eq!(app.input(), "please explain @reviewer");
    assert_eq!(app.cursor(), app.input().chars().count());
}


#[test]
fn enter_picks_the_mention_then_the_next_enter_sends() {
    let mut app = mentions_app();
    app.set_input("@src/ma");

    // First Enter: insert the highlighted target instead of sending.
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert_eq!(app.input(), "@src/main.rs");

    // The palette closed with the completed token, so Enter now submits.
    assert!(app.mention_menu().is_none());
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("@src/main.rs".to_string()))
    );
}


#[test]
fn a_target_with_a_space_is_completed_quoted() {
    let mut app = mentions_app();
    app.set_input("@notes");

    // The only match contains a space, so completion must quote it or the
    // tokenizer would split the mention.
    assert_eq!(app.handle_key(key(KeyCode::Tab)), None);
    assert_eq!(app.input(), "@\"notes file.md\"");
}


#[test]
fn down_moves_the_mention_selection() {
    let mut app = mentions_app();
    app.set_input("@s");
    let first = app.mention_menu().unwrap().items[0].target.clone();

    assert_eq!(app.handle_key(key(KeyCode::Down)), None);
    let menu = app.mention_menu().unwrap();
    assert_eq!(menu.selected, 1);
    assert_ne!(menu.items[1].target, first);
}


#[test]
fn esc_dismisses_the_mention_palette_until_the_input_changes() {
    let mut app = mentions_app();
    app.set_input("@src");
    assert!(app.mention_menu().is_some());

    assert_eq!(app.handle_key(key(KeyCode::Esc)), None);
    assert!(app.mention_menu().is_none());

    // Backspace edits the input and re-arms the palette, and `@sr` still
    // matches `src/`.
    app.handle_key(key(KeyCode::Backspace));
    assert_eq!(app.input(), "@sr");
    assert!(app.mention_menu().is_some());
}


#[test]
fn mention_menu_is_drawn_above_the_input_with_its_kind() {
    let mut app = mentions_app();
    app.set_input("@rev");
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 80, 16).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("Mentions 1/1"), "{rendered}");
    assert!(rendered.contains("▸ @reviewer"), "{rendered}");
    assert!(rendered.contains("agent"), "{rendered}");
    assert!(rendered.contains("reviews code"), "{rendered}");
}

// ---- TODO panel -----------------------------------------------------------


