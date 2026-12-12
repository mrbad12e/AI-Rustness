use super::*;

#[test]
fn busy_new_interrupts_then_dispatches_once_without_retyping() {
    let mut app = commands_app();
    app.set_busy(true);
    app.set_input("/new");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Some(Action::Interrupt));
    assert!(app.input().is_empty());
    assert!(!app.take_pending_new());
    app.set_busy(false);
    assert!(app.take_pending_new());
    assert!(!app.take_pending_new());
}

#[test]
fn command_menu_filters_navigates_and_completes() {
    let mut app = commands_app();
    app.set_input("/h");
    let menu = app.command_menu().unwrap();
    assert_eq!(
        menu.items
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["/history", "/help"]
    );
    assert_eq!(menu.selected, 0);

    assert_eq!(app.handle_key(key(KeyCode::Down)), None);
    assert_eq!(app.command_menu().unwrap().selected, 1);

    assert_eq!(app.handle_key(key(KeyCode::Tab)), None);
    assert_eq!(app.input(), "/help");
    assert!(app.command_menu().is_none());

    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("/help".to_string()))
    );
}


#[test]
fn fuzzy_matching_finds_subsequences_and_ranks_prefixes_first() {
    let mut app = commands_app();

    app.set_input("/hst");
    assert_eq!(
        app.command_menu()
            .unwrap()
            .items
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["/history"]
    );

    app.set_input("/rwd");
    assert_eq!(app.command_menu().unwrap().items[0].name, "/rewind");

    // A prefix match outranks a looser subsequence match.
    app.set_input("/st");
    let names: Vec<&str> = app
        .command_menu()
        .unwrap()
        .items
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names, vec!["/stream", "/history"]);
}


#[test]
fn palette_rows_show_argument_hints() {
    let mut app = commands_app();
    app.set_input("/str");
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 80, 16).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("/stream"));
    assert!(rendered.contains("[on|off]"));
}


#[test]
fn palette_keeps_the_description_visible_with_a_long_argument_hint() {
    let mut app = commands_app();
    app.set_input("/ag");
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 80, 16).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("/agents"));
    assert!(
        rendered.contains("manage and switch"),
        "long arguments hid the description: {rendered}"
    );
}


#[test]
fn the_mouse_command_is_offered_by_the_palette_and_runs_on_enter() {
    let mut app = commands_app();
    app.set_input("/mou");
    let menu = app.command_menu().expect("the palette should match /mouse");
    assert_eq!(menu.items[menu.selected].name, "/mouse");
    assert_eq!(menu.items[menu.selected].arguments, "[on|off]");

    // The argument hint is optional, so Enter runs the command instead of
    // completing it with a trailing space — the user can then add `off`.
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("/mouse".to_string()))
    );
    // Typing the argument is preserved and submitted as-is.
    app.set_input("/mouse off");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("/mouse off".to_string()))
    );
}


#[test]
fn partial_command_runs_on_the_first_enter() {
    let mut app = commands_app();
    app.set_input("/his");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("/history".to_string()))
    );
    assert_eq!(app.input(), "");
    assert!(app.command_menu().is_none());
}


#[test]
fn command_with_a_required_argument_completes_instead_of_running() {
    let mut app = App::new("test");
    app.set_commands(vec![CommandEntry {
        name: "/skill".to_string(),
        arguments: "<skill-name>".to_string(),
        description: "read a skill".to_string(),
    }]);
    app.set_input("/sk");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert_eq!(app.input(), "/skill ");
    assert!(app.command_menu().is_none());
}


#[test]
fn command_with_a_required_argument_after_an_optional_one_completes() {
    // `/loop [<iterations>] <task>` has an optional cap before a required task,
    // so the palette must not run the bare command when the task is missing.
    let mut app = App::new("test");
    app.set_commands(vec![CommandEntry {
        name: "/loop".to_string(),
        arguments: "[<iterations>] <task>".to_string(),
        description: "work autonomously".to_string(),
    }]);
    app.set_input("/lo");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert_eq!(app.input(), "/loop ");
    assert!(app.command_menu().is_none());
}


#[test]
fn skill_palette_offers_installed_names_and_completes_to_the_colon_form() {
    let mut app = commands_app();
    app.set_skills(vec![
        CommandEntry {
            name: "find-skills".to_string(),
            arguments: String::new(),
            description: "discovers skills".to_string(),
        },
        CommandEntry {
            name: "reverse-engineer-anything".to_string(),
            arguments: String::new(),
            description: "reverse engineering".to_string(),
        },
    ]);

    app.set_input("/skill:rev");
    let menu = app.command_menu().unwrap();
    assert_eq!(menu.items[0].name, "reverse-engineer-anything");

    // Enter picks the highlighted skill instead of submitting a partial name,
    // and leaves a trailing space so the task can be typed straight away.
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert_eq!(app.input(), "/skill:reverse-engineer-anything ");

    // The completed form is submitted by the next Enter.
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit(
            "/skill:reverse-engineer-anything".to_string()
        ))
    );
}


#[test]
fn a_task_typed_after_a_completed_skill_name_is_submitted_whole() {
    // The point of the trailing space: `/skill:<name> <task>` is the form that
    // runs the skill. Once a task is being typed the palette is out of the way
    // (`skill_query` stops at the whitespace) and Enter sends the line as typed.
    let mut app = commands_app();
    app.set_skills(vec![CommandEntry {
        name: "review".to_string(),
        arguments: String::new(),
        description: "reviews code".to_string(),
    }]);

    app.set_input("/skill:rev");
    assert_eq!(app.handle_key(key(KeyCode::Tab)), None);
    assert_eq!(app.input(), "/skill:review ");
    // The trailing space already ends the skill-name query, so the palette is
    // out of the way and the next keystrokes are the task.
    assert!(app.command_menu().is_none(), "the name query is finished");

    for ch in "check the diff".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.input(), "/skill:review check the diff");
    assert!(
        app.command_menu().is_none(),
        "a task is not a skill-name query"
    );
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("/skill:review check the diff".to_string()))
    );
}


#[test]
fn typing_a_skill_name_survives_enter_without_the_palette() {
    // With no installed skills the palette is empty, so a typed name must still
    // reach the command handler instead of being replaced by `/skill `.
    let mut app = App::new("test");
    app.set_commands(vec![CommandEntry {
        name: "/skill".to_string(),
        arguments: "<skill-name>|list".to_string(),
        description: "load a skill".to_string(),
    }]);
    app.set_input("/skill:find-skills");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("/skill:find-skills".to_string()))
    );
}


#[test]
fn completing_the_skill_command_reveals_installed_skills() {
    // Tab on `/skill` must leave the palette open on the skill list, otherwise
    // the user has to type one more character to discover the names.
    let mut app = App::new("test");
    app.set_commands(vec![CommandEntry {
        name: "/skill".to_string(),
        arguments: "<skill-name>|list".to_string(),
        description: "load a skill".to_string(),
    }]);
    app.set_skills(vec![CommandEntry {
        name: "find-skills".to_string(),
        arguments: String::new(),
        description: "discovers skills".to_string(),
    }]);

    app.set_input("/sk");
    assert_eq!(app.handle_key(key(KeyCode::Tab)), None);
    assert_eq!(app.input(), "/skill ");
    let menu = app.command_menu().expect("skill list should stay open");
    assert_eq!(menu.items[0].name, "find-skills");
}


#[test]
fn completing_the_mcp_command_reveals_its_verbs() {
    // `/mcp` alone used to complete to `/mcp ` and then show nothing, which made
    // the five verbs something the user had to remember.
    let mut app = mcp_app();
    app.set_input("/mc");
    assert_eq!(app.command_menu().unwrap().items[0].name, "/mcp");

    assert_eq!(app.handle_key(key(KeyCode::Tab)), None);
    assert_eq!(app.input(), "/mcp ");
    let names: Vec<&str> = app
        .command_menu()
        .expect("the verb list should stay open")
        .items
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names, vec!["search", "inspect", "add", "list", "remove"]);
}


#[test]
fn mcp_verbs_filter_and_complete_with_a_trailing_space() {
    let mut app = mcp_app();
    app.set_input("/mcp ad");
    let menu = app.command_menu().unwrap();
    assert_eq!(menu.items.len(), 1);
    assert_eq!(menu.items[0].name, "add");

    // A verb is completed, never submitted: just listing five words leaves the
    // user typing the name the verb needs.
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert_eq!(app.input(), "/mcp add ");
    assert!(
        app.command_menu().is_none(),
        "the trailing space ends the verb query"
    );

    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("/mcp add".to_string()))
    );
}


#[test]
fn a_fully_typed_mcp_verb_runs_on_enter() {
    // `/mcp list` takes no argument, so Enter must run it. Completing it again
    // (to `/mcp list `) left the user pressing Enter with nothing happening.
    let mut app = mcp_app();
    for ch in "/mcp list".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(
        app.command_menu().unwrap().items[0].name,
        "list",
        "the verb list should be filtered to the typed word"
    );
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("/mcp list".to_string()))
    );
    assert_eq!(app.input(), "");
}


#[test]
fn an_unknown_mcp_verb_is_submitted_for_the_parser_to_reject() {
    let mut app = mcp_app();
    for ch in "/mcp bogus".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert!(app.command_menu().is_none());
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("/mcp bogus".to_string()))
    );
}


#[test]
fn an_mcp_argument_closes_the_verb_list() {
    let mut app = mcp_app();
    app.set_input("/mcp add io.github.User/filesystem");
    assert!(
        app.command_menu().is_none(),
        "a server name is not a verb query"
    );
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit(
            "/mcp add io.github.User/filesystem".to_string()
        ))
    );
}


#[test]
fn a_command_without_verbs_keeps_the_name_only_palette() {
    // `/agents` was not given a verb list, so its argument must stay free-form
    // and its palette must not appear out of nowhere.
    let mut app = commands_app();
    app.set_subcommands(vec![(
        "/agents".to_string(),
        Vec::new(),
    )]);
    app.set_input("/agents ");
    assert!(app.command_menu().is_none());
    app.set_input("/agents ad");
    assert!(app.command_menu().is_none());
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("/agents ad".to_string()))
    );
}


#[test]
fn command_with_optional_arguments_runs_on_enter() {
    let mut app = commands_app();
    app.set_input("/str");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("/stream".to_string()))
    );
}


#[test]
fn command_menu_does_not_submit_while_busy() {
    let mut app = commands_app();
    app.set_busy(true);
    app.set_input("/h");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert_eq!(app.input(), "/h");
}


#[test]
fn esc_dismisses_the_command_menu_until_the_input_changes() {
    let mut app = commands_app();
    app.set_input("/c");
    assert!(app.command_menu().is_some());

    assert_eq!(app.handle_key(key(KeyCode::Esc)), None);
    assert!(app.command_menu().is_none());

    app.handle_key(key(KeyCode::Char('o')));
    assert_eq!(app.input(), "/co");
    let menu = app.command_menu().unwrap();
    assert_eq!(menu.items[0].name, "/compact");

    // Arguments end the command-name query.
    app.set_input("/compact now");
    assert!(app.command_menu().is_none());
}


#[test]
fn command_menu_is_drawn_above_the_input() {
    let mut app = commands_app();
    app.set_input("/h");
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 80, 16).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("Commands 1/2"));
    assert!(rendered.contains("/history"));
    assert!(rendered.contains("Enter run"));
    assert!(rendered.contains("▸ /history"));
}


#[test]
fn skill_menu_renders_skill_names_above_the_input() {
    let mut app = App::new("test");
    app.set_skills(vec![
        CommandEntry {
            name: "find-skills".to_string(),
            arguments: String::new(),
            description: "discovers skills".to_string(),
        },
        CommandEntry {
            name: "reverse-engineer-anything".to_string(),
            arguments: String::new(),
            description: "reverse engineering".to_string(),
        },
    ]);
    app.set_input("/skill:rev");
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 80, 16).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("reverse-engineer-anything"), "{rendered}");
    assert!(rendered.contains("reverse engineering"), "{rendered}");
    assert!(!rendered.contains("find-skills"), "{rendered}");
    // The long name must not push the description off the row.
    let row = rendered
        .lines()
        .find(|line| line.contains("reverse-engineer-anything"))
        .unwrap();
    assert!(row.contains("reverse engineering"), "{row}");
}


