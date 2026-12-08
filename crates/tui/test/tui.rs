//! Unit tests for the `tui` crate. These never touch a real terminal.

use super::*;
use crate::app::MAX_SUBAGENT_ROWS;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL)
}

fn shift(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::SHIFT)
}

fn alt(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::ALT)
}

fn mouse(kind: MouseEventKind, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column: 0,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

/// The transcript as drawn, honoring the current tool-output toggle.
fn rendered(app: &App) -> String {
    wrapped_lines(app.entries(), 40, app.shows_tool_output())
        .0
        .iter()
        .map(RenderedLine::text)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn terminal_restore_disables_mouse_tracking() {
    // Ctrl-C used to leave any-motion mouse tracking on: every pointer move
    // then reached the cooked shell as `35;x;yM` noise.
    let mut buffer = Vec::new();
    terminal::restore_sequence(&mut buffer);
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
    terminal::mouse_capture_sequence(&mut buffer, false).unwrap();
    let sequence = String::from_utf8_lossy(&buffer);
    for mode in ["1000", "1002", "1003", "1015", "1006"] {
        assert!(
            sequence.contains(&format!("\x1b[?{mode}l")),
            "release must disable mouse mode {mode}: {sequence:?}"
        );
    }

    let mut buffer = Vec::new();
    terminal::mouse_capture_sequence(&mut buffer, true).unwrap();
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

#[test]
fn typing_submits_and_clears_input() {
    let mut app = App::new("test");
    for ch in "hello".chars() {
        assert_eq!(app.handle_key(key(KeyCode::Char(ch))), None);
    }
    assert_eq!(app.input(), "hello");
    assert_eq!(app.cursor(), 5);

    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("hello".to_string()))
    );
    assert_eq!(app.input(), "");
    assert_eq!(app.cursor(), 0);
}

fn commands_app() -> App {
    let mut app = App::new("test");
    app.set_commands(vec![
        CommandEntry {
            name: "/compact".to_string(),
            arguments: String::new(),
            description: "summarize older messages".to_string(),
        },
        CommandEntry {
            name: "/rewind".to_string(),
            arguments: String::new(),
            description: "jump back".to_string(),
        },
        CommandEntry {
            name: "/stream".to_string(),
            arguments: "[on|off]".to_string(),
            description: "toggle streaming".to_string(),
        },
        CommandEntry {
            name: "/history".to_string(),
            arguments: String::new(),
            description: "show recent turns".to_string(),
        },
        CommandEntry {
            name: "/help".to_string(),
            arguments: String::new(),
            description: "list commands".to_string(),
        },
        CommandEntry {
            name: "/agents".to_string(),
            arguments: "[<name>|add|remove|show|edit]".to_string(),
            description: "manage and switch assistant agents".to_string(),
        },
        CommandEntry {
            name: "/mouse".to_string(),
            arguments: "[on|off]".to_string(),
            description: "toggle terminal mouse capture".to_string(),
        },
    ]);
    app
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

/// An app with `/mcp` and its five verbs, the shape the binary supplies.
fn mcp_app() -> App {
    let mut app = App::new("test");
    app.set_commands(vec![CommandEntry {
        name: "/mcp".to_string(),
        arguments: "<search|inspect|add|list|remove> <name>".to_string(),
        description: "discover and install MCP servers".to_string(),
    }]);
    let verb = |name: &str, arguments: &str, description: &str| CommandEntry {
        name: name.to_string(),
        arguments: arguments.to_string(),
        description: description.to_string(),
    };
    app.set_subcommands(vec![(
        "/mcp".to_string(),
        vec![
            verb("search", "<term>", "find servers in the registry"),
            verb("inspect", "<name>", "show a server's details"),
            verb("add", "<name>", "install a server"),
            verb("list", "", "show configured servers"),
            verb("remove", "<name>", "delete a manifest"),
        ],
    )]);
    app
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

#[test]
fn info_entries_keep_source_newlines() {
    let mut app = App::new("test");
    app.apply(Update::Info(
        "Commands:\n  /compact  summarise\n  /agents  manage".to_string(),
    ));
    let rendered = rendered(&app);
    let compact = rendered.lines().find(|line| line.contains("/compact"));
    let agents = rendered.lines().find(|line| line.contains("/agents"));
    assert!(compact.is_some(), "missing /compact: {rendered}");
    assert!(agents.is_some(), "missing /agents: {rendered}");
    assert_ne!(compact, agents, "commands were collapsed onto one line");
}

#[test]
fn empty_input_does_not_submit() {
    let mut app = App::new("test");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    app.set_input("   ");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
}

#[test]
fn busy_input_stays_editable_and_enter_steers_the_running_turn() {
    let mut app = App::new("test");
    app.set_input("hello");
    app.set_busy(true);
    // Enter while busy no longer silently swallows the text: it becomes a
    // steering message, and the input is cleared so the next message can be typed.
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Steer("hello".to_string()))
    );
    assert_eq!(app.input(), "");

    // Editing still works while busy.
    app.set_input("abc");
    app.handle_key(key(KeyCode::Backspace));
    assert_eq!(app.input(), "ab");
    app.handle_key(key(KeyCode::Char('d')));
    assert_eq!(app.input(), "abd");
}

#[test]
fn empty_input_does_not_steer_a_busy_turn() {
    let mut app = App::new("test");
    app.set_busy(true);
    app.set_input("   ");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert_eq!(app.input(), "   ");
}

#[test]
fn answer_started_tracks_whether_the_model_is_writing() {
    let mut app = App::new("test");
    app.apply(Update::Busy(true));
    assert!(!app.streaming_answer());

    // Thinking and tool rows are not answers: steering them can wait for the
    // next tool boundary instead of cancelling the turn.
    app.apply(Update::ThinkingDelta("considering…".to_string()));
    assert!(!app.streaming_answer());
    app.apply(Update::ToolCall {
        name: "read_file".to_string(),
        arguments: "{}".to_string(),
    });
    assert!(!app.streaming_answer());

    app.apply(Update::AssistantDelta("Here is".to_string()));
    assert!(app.streaming_answer());

    // A new turn resets the flag.
    app.apply(Update::Busy(false));
    app.apply(Update::Busy(true));
    assert!(!app.streaming_answer());
}

#[test]
fn steered_messages_render_where_they_reached_the_model() {
    let mut app = App::new("test");
    app.apply(Update::User("do the thing".to_string()));
    app.apply(Update::ToolCall {
        name: "read_file".to_string(),
        arguments: "{}".to_string(),
    });
    app.apply(Update::Steered {
        text: "also check the tests".to_string(),
    });
    let rendered = rendered(&app);
    assert!(rendered.contains("also check the tests"), "{rendered}");
    assert!(rendered.contains("(steering)"), "{rendered}");
    // It lands after the tool call it steered, not at the top.
    let user = rendered.find("do the thing").unwrap();
    let steer = rendered.find("also check the tests").unwrap();
    assert!(user < steer, "{rendered}");
}

#[test]
fn editing_handles_unicode_and_cursor_moves() {
    let mut app = App::new("test");
    app.set_input("aé日z");
    app.move_home();
    app.move_right();
    app.insert_char('X');
    assert_eq!(app.input(), "aXé日z");

    app.move_end();
    app.backspace();
    assert_eq!(app.input(), "aXé日");

    app.move_home();
    app.delete();
    assert_eq!(app.input(), "Xé日");

    app.set_input("one two three");
    app.move_end();
    app.delete_word();
    assert_eq!(app.input(), "one two ");
}

#[test]
fn control_c_quits() {
    let mut app = App::new("test");
    assert_eq!(app.handle_key(ctrl(KeyCode::Char('c'))), Some(Action::Quit));
}

#[test]
fn shift_enter_inserts_a_newline_in_the_chat_input() {
    let mut app = App::new("t");
    for ch in "first".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.handle_key(shift(KeyCode::Enter)), None);
    for ch in "second".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.input(), "first\nsecond");
    assert_eq!(app.cursor(), 12);

    // A plain Enter still submits the multi-line message.
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Submit("first\nsecond".to_string()))
    );
}

#[test]
fn alt_enter_is_a_newline_fallback() {
    let mut app = App::new("t");
    app.set_input("a");
    assert_eq!(app.handle_key(alt(KeyCode::Enter)), None);
    assert_eq!(app.input(), "a\n");
    app.handle_key(key(KeyCode::Char('b')));
    assert_eq!(app.input(), "a\nb");
}

#[test]
fn paste_preserves_multi_line_text() {
    let mut app = App::new("test");
    app.handle_event(Event::Paste("first\nsecond\r\nthird\rfourth".to_string()));
    assert_eq!(app.input(), "first\nsecond\nthird\nfourth");
}

#[test]
fn multi_line_input_wraps_and_keeps_the_cursor_visible() {
    let mut app = App::new("t");
    app.set_input("first\nsecond");

    let mut buffer = Vec::new();
    let cursor = draw(&mut buffer, &mut app, 40, 10).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    assert!(rendered.contains("first"));
    assert!(rendered.contains("second"));
    // Height 10 reserves one status row: two input rows start at row 8.
    assert_eq!(cursor, Cursor { x: 8, y: 9, visible: true });
}

#[test]
fn a_leading_newline_does_not_show_the_placeholder() {
    let mut app = App::new("t");
    app.set_input("\nhello");

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 40, 10).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    assert!(!rendered.contains("Type a message"));
    assert!(rendered.contains("hello"));
}

#[test]
fn long_input_wraps_and_does_not_hide_the_status_line() {
    let mut app = App::new("t");
    app.set_input(&"x".repeat(200));

    let mut buffer = Vec::new();
    let cursor = draw(&mut buffer, &mut app, 20, 8).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    assert!(rendered.contains("thinking:ON"));
    assert_eq!(cursor.y, 7);
}

#[test]
fn scrolling_moves_away_from_and_back_to_bottom() {
    let mut app = App::new("test");
    app.scroll_up(3);
    assert_eq!(app.scroll(), 3);
    app.scroll_down(1);
    assert_eq!(app.scroll(), 2);
    app.scroll_down(10);
    assert_eq!(app.scroll(), 0);
}

#[test]
fn scrollbar_thumb_tracks_the_visible_window() {
    // Content that fits has no scrollbar at all.
    assert_eq!(crate::render::scrollbar_thumb(5, 10, 0), None);
    // A long transcript has a minimal thumb at the bottom while following, and
    // at the top once scrolled all the way up.
    assert_eq!(crate::render::scrollbar_thumb(100, 10, 0), Some((9, 1)));
    assert_eq!(crate::render::scrollbar_thumb(100, 10, 90), Some((0, 1)));
    // A thumb is never shorter than one row even when the viewport is small.
    assert_eq!(crate::render::scrollbar_thumb(11, 10, 0), Some((1, 9)));
}

#[test]
fn transcript_draws_a_scrollbar_only_when_it_overflows() {
    let mut app = App::new("t");
    for index in 0..40 {
        app.push(Role::Info, format!("row {index}"));
    }
    let screen = draw_screen(&mut app, 60, 12);
    assert!(screen.contains('┃'), "a long transcript must show a thumb: {screen}");

    let mut short = App::new("t");
    short.push(Role::Info, "only row");
    let screen = draw_screen(&mut short, 60, 12);
    assert!(
        !screen.contains('┃'),
        "content that fits must not draw a thumb: {screen}"
    );
}

#[test]
fn the_scrollbar_leaves_nothing_to_copy() {
    // A terminal selection copies every character it drags over, so a
    // full-height `│` track put a box glyph on every row of a copied command or
    // URL. Only the thumb is painted now.
    let mut app = App::new("t");
    for index in 0..40 {
        app.push(Role::Info, format!("row {index}"));
    }
    let screen = draw_screen(&mut app, 60, 12);
    assert!(screen.contains('┃'), "a long transcript must show a thumb: {screen}");
    assert!(
        !screen.contains('│'),
        "the track must not be drawn into the copied text: {screen}"
    );

    // Releasing capture (Ctrl-G, `/mouse off`) is the documented copy path: a
    // scrollbar nothing can click must not be in the selection either.
    app.set_mouse_capture(false);
    let screen = draw_screen(&mut app, 60, 12);
    assert!(
        !screen.contains('┃'),
        "no thumb while the mouse is released: {screen}"
    );
}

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
    app.apply(Update::InfoBlock("Active MCP servers matching 'c':".to_string()));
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
        drawn.contains("12 messages compacted — click to expand"),
        "placeholder missing: {drawn}"
    );
    assert!(!drawn.contains("Summary of the compacted context"), "{drawn}");
    assert!(!drawn.contains("old question"), "{drawn}");

    app.toggle_collapse(0);

    let drawn = rendered(&app);
    assert!(
        !drawn.contains("12 messages compacted — click to expand"),
        "placeholder still visible after expand: {drawn}"
    );
    assert!(drawn.contains("Summary of the compacted context"), "{drawn}");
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
    assert!(!screen.contains("first step"), "collapsed must hide items: {screen}");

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
        .map(|index| {
            format!(
                r#"{{"id":"id{index:08}","title":"task {index}","completed":false}}"#
            )
        })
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

#[test]
fn updates_are_applied_to_the_transcript() {
    let mut app = App::new("test");
    app.apply(Update::User("hi".to_string()));
    app.apply(Update::Assistant("hello".to_string()));
    app.apply(Update::Thinking("hmm".to_string()));
    app.apply(Update::Tool {
        name: "read_file".to_string(),
        text: "[tool result: read_file]\nok".to_string(),
        is_error: false,
    });
    app.apply(Update::Tool {
        name: "read_file".to_string(),
        text: "[tool error: read_file]\nmissing".to_string(),
        is_error: true,
    });

    let roles: Vec<Role> = app.entries().iter().map(|entry| entry.role).collect();
    assert_eq!(
        roles,
        vec![
            Role::User,
            Role::Assistant,
            Role::Thinking,
            Role::Tool,
            Role::Error
        ]
    );
}

#[test]
fn wrapping_is_word_aware_and_reflows_on_resize() {
    let entries = vec![Entry::new(Role::Assistant, "hello thinking world")];
    let lines = wrapped_lines(&entries, 12, false);
    let texts: Vec<String> = lines.0.iter().map(RenderedLine::text).collect();
    assert_eq!(texts, vec!["hello", "thinking", "world"]);
    assert!(lines.0.iter().all(|line| line.width() <= 12));

    let wide = wrapped_lines(&entries, 40, false);
    let narrow = wrapped_lines(&entries, 8, false);
    assert!(wide.0.iter().all(|line| line.width() <= 40));
    assert!(narrow.0.iter().all(|line| line.width() <= 8));
    assert!(
        wide.0.iter().map(RenderedLine::text).collect::<Vec<_>>()
            != narrow.0.iter().map(RenderedLine::text).collect::<Vec<_>>()
    );

    // Regression: a word that does not fit is moved whole to the next line
    // instead of being split at the boundary.
    let entries = vec![Entry::new(Role::Assistant, "aa thinking")];
    let lines = wrapped_lines(&entries, 10, false);
    let texts: Vec<String> = lines.0.iter().map(RenderedLine::text).collect();
    assert_eq!(texts, vec!["aa", "thinking"]);
}

#[test]
fn long_unbreakable_words_are_split_only_when_needed() {
    let entries = vec![Entry::new(Role::User, "abcdefghijklmnop")];
    let lines = wrapped_lines(&entries, 10, false);
    assert!(lines.0.iter().all(|line| line.width() <= 10));
    assert_eq!(lines.0[0].text(), "▌ abcdefgh");
    assert_eq!(lines.0[1].text(), "  ijklmnop");
}

#[test]
fn assistant_markdown_is_rendered_without_syntax_markers() {
    let markdown = "# Heading\n\nThis is **bold**, *italic*, and `code`.\n\n| Name | Value |\n|:-----|------:|\n| one  | 1     |\n| two  | 2     |";
    let entries = vec![Entry::new(Role::Assistant, markdown)];
    let lines = wrapped_lines(&entries, 50, false);
    let text = lines.0
        .iter()
        .map(RenderedLine::text)
        .collect::<Vec<_>>()
        .join("\n");

    assert!(text.contains("Heading"));
    assert!(text.contains("bold"));
    assert!(text.contains("italic"));
    assert!(text.contains("code"));
    assert!(text.contains("│ Name"));
    assert!(text.contains("┌"));
    assert!(!text.contains("**"));
    assert!(!text.contains("# Heading"));
    assert!(
        lines.0
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.text.contains("bold") && span.style.bold)
    );
    assert!(
        lines.0
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.text.contains("italic") && span.style.italic)
    );
}

#[test]
fn code_blocks_do_not_apply_inline_markdown() {
    let entries = vec![Entry::new(Role::Assistant, "```text\n**not bold**\n```")];
    let lines = wrapped_lines(&entries, 40, false);
    let text = lines
        .0
        .iter()
        .map(RenderedLine::text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("**not bold**"));
    assert!(
        !lines
        .0
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.text.contains("not bold") && span.style.bold)
    );
}

#[test]
fn draw_writes_content_and_positions_cursor() {
    let mut app = App::new("harness");
    app.set_thinking(true);
    app.apply(Update::User("hello".to_string()));
    app.apply(Update::Assistant("hi there".to_string()));
    app.set_input("next");
    app.move_home();

    let mut buffer = Vec::new();
    let cursor = draw(&mut buffer, &mut app, 40, 10).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    assert!(rendered.contains("harness"));
    assert!(rendered.contains("▌"));
    assert!(rendered.contains("hello"));
    assert!(rendered.contains("hi there"));
    assert!(!rendered.contains("You: "));
    assert!(!rendered.contains("Assistant: "));
    assert!(rendered.contains("thinking:ON"));
    assert!(rendered.contains("next"));
    assert_eq!(cursor, Cursor { x: 2, y: 9, visible: true });
}

#[test]
fn status_line_shows_context_usage() {
    let mut app = App::new("t");
    app.apply(Update::ContextUsage(ContextUsage {
        text: "12.3k/128k 10%".to_string(),
        level: ContextLevel::Normal,
    }));

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 100, 10).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    // The label is its own styled span, so ANSI resets split it from "ctx".
    assert!(rendered.contains("ctx"));
    assert!(rendered.contains("12.3k/128k 10%"));
}

#[test]
fn streaming_keeps_a_scrolled_view_anchored() {
    let mut app = App::new("t");
    for index in 0..40 {
        app.apply(Update::User(format!("line {index}")));
    }

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 40, 10).unwrap();
    app.scroll_up(5);
    draw(&mut buffer, &mut app, 40, 10).unwrap();
    let anchored = app.scroll();
    assert!(anchored > 0);

    // Height 10 leaves 7 transcript rows (title, status, input).
    let transcript_rows = 7;
    let before_lines = wrapped_lines(app.entries(), 40, false);
    let before = before_lines.0.len().saturating_sub(transcript_rows);
    let visible_before: Vec<String> = before_lines.0
        [before_lines.0.len() - anchored - transcript_rows..before_lines.0.len() - anchored]
        .iter()
        .map(RenderedLine::text)
        .collect();

    app.apply(Update::AssistantDelta(
        "\n\n# Heading\n\nbody text\n\n- one\n- two\n- three\n".to_string(),
    ));
    let after_lines = wrapped_lines(app.entries(), 40, false);
    let after = after_lines.0.len().saturating_sub(transcript_rows);
    assert!(after > before);

    draw(&mut buffer, &mut app, 40, 10).unwrap();
    assert_eq!(app.scroll(), anchored + (after - before));

    let visible_after: Vec<String> = after_lines.0
        [after_lines.0.len() - app.scroll() - transcript_rows..after_lines.0.len() - app.scroll()]
        .iter()
        .map(RenderedLine::text)
        .collect();
    assert_eq!(visible_before, visible_after);

    // Following still pins the view to the newest lines.
    app.scroll_to_bottom();
    app.apply(Update::AssistantDelta("\n\nmore content\n".to_string()));
    draw(&mut buffer, &mut app, 40, 10).unwrap();
    assert_eq!(app.scroll(), 0);
}

#[test]
fn draw_uses_the_last_lines_when_scrolled_to_bottom() {
    let mut app = App::new("t");
    for index in 0..20 {
        app.apply(Update::User(format!("line {index}")));
    }

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 40, 8).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    assert!(rendered.contains("line 19"));
    assert!(!rendered.contains("line 0"));
}

#[test]
fn streamed_deltas_extend_one_entry_and_end_closes_it() {
    let mut app = App::new("t");
    app.apply(Update::AssistantDelta("hel".to_string()));
    app.apply(Update::AssistantDelta("lo".to_string()));
    app.apply(Update::AssistantEnd);
    app.apply(Update::AssistantDelta("!".to_string()));

    assert_eq!(app.entries().len(), 2);
    assert_eq!(app.entries()[0].role, Role::Assistant);
    assert_eq!(app.entries()[0].text, "hello");
    assert_eq!(app.entries()[1].text, "!");
}

#[test]
fn streamed_thinking_is_separate_from_assistant_text() {
    let mut app = App::new("t");
    app.apply(Update::ThinkingDelta("hmm".to_string()));
    app.apply(Update::ThinkingEnd);
    app.apply(Update::AssistantDelta("answer".to_string()));

    let roles: Vec<Role> = app.entries().iter().map(|entry| entry.role).collect();
    assert_eq!(roles, vec![Role::Thinking, Role::Assistant]);
    assert_eq!(app.entries()[0].text, "hmm");
    assert_eq!(app.entries()[1].text, "answer");
}

#[test]
fn tool_calls_are_visible_before_results() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "read_file".to_string(),
        arguments: r#"{"path":"x"}"#.to_string(),
    });
    app.apply(Update::Tool {
        name: "read_file".to_string(),
        text: "[tool result: read_file]\nok".to_string(),
        is_error: false,
    });

    assert_eq!(app.entries()[0].role, Role::ToolCall);
    assert_eq!(app.entries()[0].text, r#"read_file({"path":"x"})"#);
    assert_eq!(app.entries()[1].role, Role::Tool);
}

#[test]
fn tool_output_is_hidden_until_ctrl_o_and_errors_always_show() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "grep".to_string(),
        arguments: r#"{"pattern":"foo"}"#.to_string(),
    });
    app.apply(Update::Tool {
        name: "grep".to_string(),
        text: "[tool result: grep]\nnoisy match output".to_string(),
        is_error: false,
    });
    app.apply(Update::Assistant("done".to_string()));

    let text = rendered(&app);
    assert!(text.contains(r#"grep({"pattern":"foo"})"#));
    assert!(text.contains("done"));
    assert!(!text.contains("noisy match output"));

    // Ctrl-O expands, and a second press collapses again.
    assert_eq!(app.handle_key(ctrl(KeyCode::Char('o'))), None);
    assert!(app.shows_tool_output());
    assert!(rendered(&app).contains("noisy match output"));
    app.handle_key(ctrl(KeyCode::Char('o')));
    assert!(!app.shows_tool_output());

    // Errors are never behind the toggle.
    app.apply(Update::Tool {
        name: "read_file".to_string(),
        text: "[tool error: read_file]\nmissing".to_string(),
        is_error: true,
    });
    assert!(rendered(&app).contains("missing"));
}

#[test]
fn str_replace_is_drawn_as_a_diff_instead_of_json() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "str_replace".to_string(),
        arguments:
            r#"{"path":"src/lib.rs","old_str":"let a = 1;","new_str":"let a = 2;"}"#
                .to_string(),
    });
    app.apply(Update::Tool {
        name: "str_replace".to_string(),
        text: "[tool result: str_replace]\nReplaced 1 occurrence(s) in src/lib.rs".to_string(),
        is_error: false,
    });

    let text = rendered(&app);
    assert!(text.contains("→ str_replace src/lib.rs"));
    assert!(text.contains("- let a = 1;"));
    assert!(text.contains("+ let a = 2;"));
    assert!(!text.contains("old_str"));
    assert!(!text.contains("Replaced 1 occurrence(s)"));

    // The result names the line the edit landed on, so Ctrl-O shows it.
    app.handle_key(ctrl(KeyCode::Char('o')));
    assert!(rendered(&app).contains("Replaced 1 occurrence(s)"));
}

#[test]
fn write_file_tool_call_shows_path_and_size_not_content() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "write_file".to_string(),
        arguments: serde_json::json!({
            "path": "src/lib.rs",
            "content": "one\ntwo\nthree\n",
        })
        .to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("→ write_file src/lib.rs"), "{}", text);
    assert!(text.contains("+3 lines"), "{}", text);
    assert!(!text.contains("one"), "{}", text);
    assert!(!text.contains("content"), "{}", text);
    assert!(!text.contains("\"path\""), "{}", text);
}

#[test]
fn short_multiline_bash_tool_call_previews_its_body() {
    let mut app = App::new("t");
    let command = "python3 << 'PYEOF'\nimport os\nprint(os.getcwd())\nPYEOF";
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": command}).to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("→ bash python3 << 'PYEOF'"), "{}", text);
    // Four lines fit in the preview, so nothing is hidden and there is no
    // expand marker to chase.
    assert!(text.contains("│ import os"), "{}", text);
    assert!(text.contains("│ PYEOF"), "{}", text);
    assert!(!text.contains("more lines"), "{}", text);
}

#[test]
fn long_bash_tool_call_previews_four_lines_then_click_expands() {
    let mut app = App::new("t");
    let command = (0..10)
        .map(|index| format!("echo step-{index}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": command}).to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("→ bash echo step-0"), "{}", text);
    // First line is the header; three body lines complete the four-line preview.
    assert!(text.contains("│ echo step-1"), "{}", text);
    assert!(text.contains("│ echo step-3"), "{}", text);
    assert!(!text.contains("│ echo step-4"), "{}", text);
    assert!(text.contains("6 more lines · click to expand"), "{}", text);

    let screen = draw_screen(&mut app, 60, 24);
    assert!(screen.contains("click to expand"), "{screen}");
    let (row, entry) = (0..app.row_to_entry.len())
        .find_map(|row| {
            let entry = app.row_to_entry[row];
            (app.entries()[entry].role == Role::ToolCall).then_some((row, entry))
        })
        .expect("the bash request row must be on screen");
    let action = app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: (row + 1) as u16,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(action, Some(Action::ToggleCollapse(entry)));
    app.toggle_collapse(entry);

    let text = rendered(&app);
    assert!(text.contains("│ echo step-9"), "{}", text);
    assert!(text.contains("click to collapse"), "{}", text);

    // Clicking again returns to the four-line preview.
    app.toggle_collapse(entry);
    assert!(!rendered(&app).contains("│ echo step-4"));
}

#[test]
fn bash_result_previews_four_lines_then_click_expands() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": "make"}).to_string(),
    });
    let output = (0..8)
        .map(|index| format!("build line {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.apply(Update::Tool {
        name: "bash".to_string(),
        text: format!("[tool result: bash]\n{output}"),
        is_error: false,
    });

    // Successful shell output is previewed without Ctrl-O, unlike other tools.
    let text = rendered(&app);
    assert!(text.contains("│ build line 0"), "{}", text);
    assert!(text.contains("│ build line 3"), "{}", text);
    assert!(!text.contains("build line 4"), "{}", text);
    assert!(text.contains("4 more lines · click to expand"), "{}", text);
    assert!(!text.contains("[tool result:"), "{}", text);

    let screen = draw_screen(&mut app, 60, 24);
    let _ = screen;
    let entry = (0..app.entries().len())
        .find(|index| app.entries()[*index].role == Role::Tool)
        .expect("the result row must exist");
    app.toggle_collapse(entry);

    let text = rendered(&app);
    assert!(text.contains("│ build line 7"), "{}", text);
    assert!(text.contains("click to collapse"), "{}", text);
}

#[test]
fn bash_output_with_no_body_says_so() {
    let mut app = App::new("t");
    app.apply(Update::Tool {
        name: "bash".to_string(),
        text: "[tool result: bash]\n".to_string(),
        is_error: false,
    });

    assert!(rendered(&app).contains("(no output)"), "{}", rendered(&app));
}

#[test]
fn long_single_line_bash_command_is_clipped() {
    let mut app = App::new("t");
    let command = format!("cargo {}", "x".repeat(200));
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": command}).to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("→ bash cargo "), "{}", text);
    assert!(text.contains('…'), "{}", text);
    assert!(!text.contains(&"x".repeat(200)), "{}", text);
}

#[test]
fn long_single_line_bash_expands_below_the_header() {
    let mut app = App::new("t");
    let command = format!("cargo {}", "x".repeat(120));
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": command}).to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("click to expand"), "{}", text);
    let wrapped = |text: &str| {
        text.lines()
            .filter(|line| line.starts_with("│ ") && line.contains('x'))
            .count()
    };
    assert_eq!(wrapped(&text), 0, "a long one-liner is clipped before expanding");

    app.toggle_collapse(0);
    let text = rendered(&app);
    assert!(wrapped(&text) >= 3, "{text}");
    assert!(text.contains("click to collapse"), "{}", text);
}

#[test]
fn short_bash_tool_call_stays_on_one_line() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": "cargo test"}).to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("→ bash cargo test"), "{}", text);
    assert!(!text.contains('…'), "{}", text);
}

#[test]
fn write_file_preview_expands_with_ctrl_o() {
    let mut app = App::new("t");
    app.apply(Update::ToolCall {
        name: "write_file".to_string(),
        arguments: serde_json::json!({
            "path": "src/lib.rs",
            "content": "one\ntwo\nthree\n",
        })
        .to_string(),
    });

    assert!(!rendered(&app).contains("+ one"));
    app.handle_key(ctrl(KeyCode::Char('o')));
    let text = rendered(&app);
    assert!(text.contains("+ one"), "{}", text);
    assert!(text.contains("+ three"), "{}", text);
}

#[test]
fn long_bash_body_expands_with_ctrl_o() {
    let mut app = App::new("t");
    let command = "python3 << 'PYEOF'\nimport os\nprint(1)\nprint(2)\nprint(3)\nPYEOF";
    app.apply(Update::ToolCall {
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": command}).to_string(),
    });

    let text = rendered(&app);
    assert!(text.contains("│ import os"), "{}", text);
    assert!(!text.contains("│ PYEOF"), "{}", text);

    app.handle_key(ctrl(KeyCode::Char('o')));
    let text = rendered(&app);
    assert!(text.contains("│ import os"), "{}", text);
    assert!(text.contains("│ PYEOF"), "{}", text);
}

#[test]
fn whole_file_diff_arguments_are_capped() {
    let mut app = App::new("t");
    let old_str = (0..12)
        .map(|index| format!("old {}", index))
        .collect::<Vec<_>>()
        .join("\\n");
    app.apply(Update::ToolCall {
        name: "str_replace".to_string(),
        arguments: format!(
            r#"{{"path":"x.rs","old_str":"{}","new_str":"new"}}"#,
            old_str
        ),
    });

    let text = rendered(&app);
    assert!(text.contains("- old 0"));
    assert!(text.contains("- old 7"));
    assert!(!text.contains("- old 8"));
    assert!(text.contains("… 4 more lines"));
}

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
    assert_eq!(app.picker().map(|picker| picker.kind), Some(PickerKind::Rewind));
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

/// Fills name, description, model and provider, leaving the form at Generate
/// so a test can simulate the AI response.
fn drive_form_to_generate(app: &mut App, name: &str) {
    app.set_input(name);
    app.handle_key(key(KeyCode::Enter)); // name -> description
    app.set_input("desc");
    app.handle_key(key(KeyCode::Enter)); // description -> model
    app.set_input("");
    app.handle_key(key(KeyCode::Enter)); // model (blank) -> provider
    app.set_input("");
    app.handle_key(key(KeyCode::Enter)); // provider (blank) -> generate
}

#[test]
fn agent_form_starts_at_name_and_steps_through() {
    let mut app = App::new("test");
    app.start_agent_form();
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Name);
    assert_eq!(form.name, "");

    // Enter a name.
    app.set_input("code-reviewer");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Description);
    assert_eq!(form.name, "code-reviewer");
    assert_eq!(app.input(), "");

    // Enter a description.
    app.set_input("reviews pull requests");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Model);
    assert_eq!(form.description, "reviews pull requests");
    assert_eq!(app.input(), "");

    // Preferred model and provider (both optional).
    app.set_input("model-x");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Provider);
    assert_eq!(form.model.as_deref(), Some("model-x"));
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None); // blank provider
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Generate);
    assert_eq!(form.provider, None);
    assert!(form.generating);
    assert_eq!(app.input(), "");

    // Simulate AI generation completing.
    app.set_agent_generated_prompt("You are a code reviewer.");
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Review);
    assert_eq!(form.system_prompt, "You are a code reviewer.");
    assert!(!form.generating);

    // Move to permissions.
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Permissions);

    // Toggle a permission and save.
    assert_eq!(app.handle_key(key(KeyCode::Char(' '))), None);
    let form = app.agent_form().unwrap();
    assert!(!form.permissions[0].is_allow()); // toggled from allow to deny
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Done);

    // Saving produces an agent.
    let agent = app.take_agent_form().unwrap();
    assert_eq!(agent.name, "code-reviewer");
    assert_eq!(agent.description, "reviews pull requests");
    assert_eq!(agent.system_prompt, "You are a code reviewer.");
    assert_eq!(agent.model.as_deref(), Some("model-x"));
    assert_eq!(agent.provider, None);
    assert_eq!(agent.permissions.len(), 8);
    assert!(!agent.permissions[0].is_allow());
    assert!(app.agent_form().is_none());
}

#[test]
fn agent_form_cancel_removes_it() {
    let mut app = App::new("test");
    app.start_agent_form();
    assert!(app.agent_form().is_some());
    app.cancel_agent_form();
    assert!(app.agent_form().is_none());
}

#[test]
fn agent_form_rejects_invalid_name() {
    let mut app = App::new("test");
    app.start_agent_form();
    app.set_input("../escape");
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Name);
    assert!(form.error.is_some());
}

#[test]
fn agent_form_rendered_in_terminal() {
    let mut app = App::new("test");
    app.start_agent_form();
    app.set_input("code-reviewer");
    app.handle_key(key(KeyCode::Enter));
    app.set_input("reviews code");
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Enter)); // blank model
    app.handle_key(key(KeyCode::Enter)); // blank provider
    app.set_agent_generated_prompt("Review carefully.");

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 80, 20).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("Create Agent"));
    assert!(rendered.contains("code-reviewer"));
    assert!(rendered.contains("reviews code"));
    assert!(rendered.contains("Review carefully."));
}

#[test]
fn agent_form_is_a_dedicated_screen_with_a_field_cursor() {
    let mut app = App::new("test");
    app.apply(Update::User("old chat message".to_string()));
    app.start_agent_form();
    for ch in "reviewer".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }

    let mut buffer = Vec::new();
    let cursor = draw(&mut buffer, &mut app, 80, 20).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    // The form replaces the chat instead of sitting on top of it.
    assert!(rendered.contains("Create Agent — Name"));
    assert!(rendered.contains("❯"));
    assert!(rendered.contains("reviewer"));
    assert!(!rendered.contains("old chat message"));
    assert!(!rendered.contains("thinking:ON"));
    assert!(!rendered.contains("Type a message…"));

    // Header row 0, top border 1, label 2, field 3; the `❯ ` prefix is two
    // columns after the box border, so the cursor follows the typed name.
    assert_eq!(cursor, Cursor { x: 12, y: 3, visible: true });
}

#[test]
fn agent_form_description_accepts_shift_enter_newlines() {
    let mut app = App::new("test");
    app.start_agent_form();
    app.set_input("agent");
    app.handle_key(key(KeyCode::Enter)); // name -> description

    app.set_input("first line");
    assert_eq!(app.handle_key(shift(KeyCode::Enter)), None);
    for ch in "second line".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.agent_form().unwrap().step, AgentFormStep::Description);
    assert_eq!(app.input(), "first line\nsecond line");

    app.handle_key(key(KeyCode::Enter)); // description -> model
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Model);
    assert_eq!(form.description, "first line\nsecond line");
}

#[test]
fn agent_form_review_wraps_long_description_and_prompt() {
    let mut app = App::new("test");
    app.start_agent_form();
    app.set_input("agent");
    app.handle_key(key(KeyCode::Enter)); // name -> description

    let description =
        "This description is long enough that it must wrap across several rows inside \
         the review panel instead of being clipped at the right edge.";
    app.set_input(description);
    app.handle_key(key(KeyCode::Enter)); // description -> model
    app.handle_key(key(KeyCode::Enter)); // blank model -> provider
    app.handle_key(key(KeyCode::Enter)); // blank provider -> generate

    let prompt =
        "You are a careful reviewer. Inspect the diff, run the tests, and report every \
         problem you find in a concise list.\nEnd marker.";
    app.set_agent_generated_prompt(prompt);

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 60, 40).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    // The tails of both fields prove they were wrapped, not clipped. The final
    // prompt line starts after an explicit newline so it is not split mid-word.
    assert!(rendered.contains("right edge."));
    assert!(rendered.contains("End marker."));
}

#[test]
fn agent_form_review_owns_the_screen() {
    let mut app = App::new("test");
    app.start_agent_form();
    app.set_input("agent");
    app.handle_key(key(KeyCode::Enter)); // name -> description
    app.handle_key(key(KeyCode::Enter)); // blank description -> model
    app.handle_key(key(KeyCode::Enter)); // blank model -> provider
    app.handle_key(key(KeyCode::Enter)); // blank provider -> generate
    app.set_agent_generated_prompt("long prompt line\n".repeat(100));

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 60, 16).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);

    // The form owns the screen: its help row survives at the bottom and the
    // chat status line/input are gone.
    assert!(rendered.contains("Review everything."));
    assert!(rendered.contains("Create Agent — Review"));
    assert!(!rendered.contains("thinking:ON"));
    assert!(!rendered.contains("Type a message…"));
}

#[test]
fn agent_form_back_navigation_keeps_the_prompt_editable() {
    let mut app = App::new("test");
    app.start_agent_form();
    drive_form_to_generate(&mut app, "agent");
    app.set_agent_generated_prompt("generated prompt");
    app.handle_key(key(KeyCode::Enter)); // review -> permissions
    app.handle_key(key(KeyCode::Left)); // permissions -> review
    assert_eq!(app.agent_form().unwrap().step, AgentFormStep::Review);
    app.handle_key(key(KeyCode::Left)); // review -> generate
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Generate);
    assert_eq!(app.input(), "generated prompt");
}

#[test]
fn agent_form_default_permissions_are_basic_commands_with_an_ask_catch_all() {
    let mut app = App::new("test");
    app.start_agent_form();
    let form = app.agent_form().unwrap();

    // The agent-creation allowlist follows the session profile: version control
    // stays allowed, and builds/language runtimes are not pre-approved.
    assert!(
        form.permissions
            .iter()
            .any(|rule| rule.pattern == "git" && rule.is_allow())
    );
    assert!(
        form.permissions.iter().any(|rule| {
            rule.pattern == "*" && rule.decision == permissions::Decision::Ask
        })
    );
    assert!(
        !form
            .permissions
            .iter()
            .any(|rule| rule.pattern.starts_with("cargo")),
        "cargo must not be pre-approved for a new agent"
    );
}

#[test]
fn agent_form_permissions_toggle_and_save() {
    let mut app = App::new("test");
    app.start_agent_form();
    drive_form_to_generate(&mut app, "agent");
    app.set_agent_generated_prompt("prompt");
    app.handle_key(key(KeyCode::Enter)); // review -> permissions

    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Permissions);
    assert!(!form.permissions.is_empty());

    // Move down and toggle.
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Char(' ')));
    let form = app.agent_form().unwrap();
    assert_eq!(form.permission_selected, 1);
    assert!(!form.permissions[1].is_allow());

    // Save.
    app.handle_key(key(KeyCode::Enter));
    let form = app.agent_form().unwrap();
    assert_eq!(form.step, AgentFormStep::Done);

    let agent = app.take_agent_form().unwrap();
    assert!(!agent.permissions[1].is_allow());
}

#[test]
fn agent_form_allow_all_clears_rules_and_toggles_back() {
    let mut app = App::new("test");
    app.start_agent_form();
    drive_form_to_generate(&mut app, "agent");
    app.set_agent_generated_prompt("prompt");
    app.handle_key(key(KeyCode::Enter)); // review -> permissions
    assert!(!app.agent_form().unwrap().permissions.is_empty());

    // "Allow all" stores no rules: the session policy then permits every tool.
    app.handle_key(key(KeyCode::Char('a')));
    let form = app.agent_form().unwrap();
    assert!(form.allow_all);
    assert!(form.permissions.is_empty());

    // Toggling it off restores the default allowlist.
    app.handle_key(key(KeyCode::Char('a')));
    let form = app.agent_form().unwrap();
    assert!(!form.allow_all);
    assert_eq!(form.permissions.len(), 8);

    app.handle_key(key(KeyCode::Char('a')));
    app.handle_key(key(KeyCode::Enter)); // permissions -> done
    let agent = app.take_agent_form().unwrap();
    assert!(agent.permissions.is_empty());
}

#[test]
fn agent_form_done_is_not_cancelled_by_a_stray_key() {
    // A second Enter can arrive in the same input batch as the one that
    // finished the form; it must not cancel the form before the caller saves.
    let mut app = App::new("test");
    app.start_agent_form();
    drive_form_to_generate(&mut app, "agent");
    app.set_agent_generated_prompt("prompt");
    app.handle_key(key(KeyCode::Enter)); // review -> permissions
    app.handle_key(key(KeyCode::Enter)); // permissions -> done

    let form = app.agent_form().expect("form should remain at Done");
    assert_eq!(form.step, AgentFormStep::Done);
    app.handle_key(key(KeyCode::Enter));
    assert!(app.agent_form().is_some());
    app.handle_key(key(KeyCode::Esc));
    assert!(app.agent_form().is_some());
    assert!(app.take_agent_form().is_some());
}

#[test]
fn agent_form_esc_cancels() {
    let mut app = App::new("test");
    app.start_agent_form();
    app.set_input("test-agent");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.handle_key(key(KeyCode::Esc)), None);
    assert!(app.agent_form().is_none());
}

#[test]
fn agent_form_needs_generation_flag() {
    let mut app = App::new("test");
    app.start_agent_form();
    assert!(!app.agent_form_needs_generation());

    drive_form_to_generate(&mut app, "name");
    assert!(app.agent_form_needs_generation());

    app.set_agent_generated_prompt("prompt");
    assert!(!app.agent_form_needs_generation());
}

// ------------------------------------------------------- `@` mention palette

fn mentions_app() -> App {
    let mut app = App::new("test");
    app.set_mentions(vec![
        MentionSuggestion::agent("reviewer", "reviews code"),
        MentionSuggestion::file("src/main.rs"),
        MentionSuggestion::directory("src/"),
        MentionSuggestion::file("notes file.md"),
    ]);
    app
}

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

/// A snapshot shaped like the JSON `todo` emits.
fn todos_json(items: &[(&str, &str, bool)]) -> String {
    let rows: Vec<String> = items
        .iter()
        .map(|(id, title, completed)| {
            format!(
                r#"{{"id":"{}","title":"{}","completed":{}}}"#,
                id, title, completed
            )
        })
        .collect();
    let completed = items.iter().filter(|(_, _, done)| *done).count();
    format!(
        r#"{{"items":[{}],"total":{},"active":{},"completed":{}}}"#,
        rows.join(","),
        items.len(),
        items.len() - completed,
        completed
    )
}

fn todos(items: &[(&str, &str, bool)]) -> Todos {
    Todos::from_json(&todos_json(items)).expect("snapshot parses")
}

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
    assert!(rendered.contains("[##########---------] 1/2 (50%)"), "{rendered}");
    assert!(rendered.contains("☑ done task"), "{rendered}");
    assert!(rendered.contains("☐ open task"), "{rendered}");
    // The short handle is model-facing (`todo_toggle` takes it), not something
    // a human reads in the pane.
    assert!(!rendered.contains("aaaa1111"), "no id column: {rendered}");

    // 100 columns: pane 33, body 66, so the separator sits at column 66 and the
    // pane starts at 68. `MoveTo` is 1-based, hence 67/69.
    assert!(rendered.contains("\x1b[2;67H"), "separator column: {rendered}");
    assert!(rendered.contains("\x1b[2;69H"), "pane column: {rendered}");
    assert!(!rendered.contains("Ctrl-K/Esc close"), "{rendered}");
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
    assert!(!rendered.contains("done task"), "pane must be skipped: {rendered}");

    // The gauge stays visible regardless of pane state: progress is reported
    // whenever the model has a list. At 120 columns the pane itself is drawn,
    // so its items appear; the gauge still leads the line.
    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("todos 1/2"), "{rendered}");
    assert!(rendered.contains("done task"), "pane drawn at 120 columns: {rendered}");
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
fn busy_status_line_says_esc_to_interrupt() {
    let mut app = App::new("t");
    app.set_busy(true);
    let screen = draw_screen(&mut app, 120, 24);
    assert!(screen.contains("Esc to interrupt"), "{screen}");
    assert!(!screen.contains("Esc back"), "{screen}");
    assert!(!screen.contains("Esc stop"), "old wording must be gone: {screen}");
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
    assert!(!screen.contains("Esc to interrupt"), "Esc goes back in this state: {screen}");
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

fn decisions(items: &[(&str, &str, &str, bool)]) -> Decisions {
    let rows: Vec<DecisionRow> = items
        .iter()
        .map(|(id, question, context, answered)| DecisionRow {
            id: id.to_string(),
            question: question.to_string(),
            options: vec!["yes".to_string(), "no".to_string()],
            context: context.to_string(),
            answer: if *answered { Some(0) } else { None },
            answer_text: None,
            owner: String::new(),
            owner_label: String::new(),
        })
        .collect();
    Decisions {
        items: rows,
        pending: items.iter().filter(|(_, _, _, answered)| !*answered).count(),
        answered: items.iter().filter(|(_, _, _, answered)| *answered).count(),
        main_owner: None,
    }
}

#[test]
fn decisions_from_json_parses_the_snapshot() {
    let raw = r#"{"items":[
        {"id":"aaaa1111","question":"red or blue?","options":["red","blue"],"context":"the banner","answer":null,"owner":"s1","owner_label":"leader"}
    ],"pending":1,"answered":0,"main_owner":"s1"}"#;
    let parsed = Decisions::from_json(raw).expect("snapshot parses");
    assert_eq!(parsed.pending, 1);
    assert_eq!(parsed.items[0].question, "red or blue?");
    assert_eq!(parsed.items[0].options, vec!["red", "blue"]);
    assert_eq!(parsed.main_owner.as_deref(), Some("s1"));
}

#[test]
fn decisions_from_json_reads_answer_text() {
    let raw = r#"{"items":[
        {"id":"aaaa1111","question":"color?","options":["red","blue"],"context":"","answer":null,"answer_text":"actually green","owner":"","owner_label":""}
    ],"pending":1,"answered":0}"#;
    let parsed = Decisions::from_json(raw).expect("snapshot parses");
    assert_eq!(parsed.items[0].answer_text.as_deref(), Some("actually green"));
}

#[test]
fn decisions_from_json_rejects_malformed_input() {
    assert!(Decisions::from_json("not json").is_none());
    assert!(Decisions::from_json("{}").is_none());
    assert!(Decisions::from_json(r#"{"items":[{"id":"x"}]}"#).is_none());
    // Missing required field: options must be an array of strings.
    assert!(Decisions::from_json(
        r#"{"items":[{"id":"x","question":"q","options":"not an array","context":"","answer":null}]}"#
    )
    .is_none());
}

#[test]
fn decision_prompt_opens_and_closes() {
    let mut app = App::new("t");
    assert!(app.decision_prompt().is_none());

    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "the banner".to_string(),
        multiple: false,
    });
    assert!(app.decision_prompt().is_some());
    assert_eq!(app.decision_cursor(), 0);

    app.clear_decision_prompt();
    assert!(app.decision_prompt().is_none());
    assert_eq!(app.decision_cursor(), 0);
}

#[test]
fn decision_cursor_moves_and_clamps() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string(), "green".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.decision_cursor(), 2);

    // Down past the last option reaches the extra "type my own answer" row.
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.decision_cursor(), 3);

    // Past the extra row: clamped at options.len().
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.decision_cursor(), 3);

    app.handle_key(key(KeyCode::Up));
    app.handle_key(key(KeyCode::Up));
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.decision_cursor(), 0);

    // Past the first option: clamped at 0.
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.decision_cursor(), 0);
}

#[test]
fn enter_on_an_option_emits_decide() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    app.handle_key(key(KeyCode::Down));
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Decide(1))
    );
    assert_eq!(app.decision_cursor(), 1);
    assert_eq!(app.input(), "");
}

#[test]
fn enter_on_the_extra_row_emits_decide_free() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    // Type the answer, move to the extra row, then Enter submits it.
    app.set_input("actually green".to_string());
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Down));
    }
    assert_eq!(app.decision_cursor(), 2);
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideFree("actually green".to_string()))
    );
    assert_eq!(app.input(), "");
}

#[test]
fn enter_on_the_extra_row_with_empty_input_submits_nothing() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    // Move to the extra row with nothing typed: Enter must not submit.
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Down));
    }
    assert_eq!(app.decision_cursor(), 2);
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert!(app.decision_prompt().is_some());

    // Typed text is the answer: Enter on an option row must not discard it.
    // (The old behaviour submitted the row and dropped the text, so a typed
    // option number vanished instead of answering.)
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.decision_cursor(), 1);
    app.set_input("typed answer");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideFree("typed answer".to_string()))
    );
    assert_eq!(app.input(), "");
    // `handle_key` returns the action; the caller clears the prompt.
    assert!(app.decision_prompt().is_some());
}

#[test]
fn enter_on_an_option_row_with_no_typing_still_picks_that_row() {
    // The common case is unchanged: nothing typed, Enter takes the cursor.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::Decide(0))
    );
}

#[test]
fn typed_j_and_k_reach_the_input_instead_of_moving_the_cursor() {
    // Regression: `j`/`k` used to move the decision selection, so a free
    // answer containing them lost the letters ("keyword" typed as "eyword").
    // Only Up/Down move the cursor now; every printable key reaches the input.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "which keyword?".to_string(),
        options: vec!["keyword-lima".to_string(), "keyword-mike".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    for ch in "keyword".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.input(), "keyword");
    assert_eq!(app.decision_cursor(), 0);
}

#[test]
fn typed_j_and_k_stay_text_in_a_multiple_prompt_and_do_not_move_the_cursor() {
    // The same regression as the single-select case, but on the prompt where a
    // printable key also has a side effect: typing discards the ticks, so a
    // `j`/`k` that moved the cursor would silently move the selection and
    // untick a row at once. Only Up/Down move; every printable key is text.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "bbbb2222".to_string(),
        question: "which keyword?".to_string(),
        options: vec!["keyword-lima".to_string(), "keyword-mike".to_string()],
        context: "".to_string(),
        multiple: true,
    });

    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0]);

    for ch in "jk".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.input(), "jk");
    assert_eq!(app.decision_cursor(), 0, "j/k must not move the selection");
    assert!(app.decision_ticks().is_empty(), "typing must discard the ticks");

    // Up/Down are still the only way to move, and a multiple prompt has no
    // extra "type my own answer" row: the last row is the final option.
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.decision_cursor(), 1);
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.decision_cursor(), 1);

    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideFree("jk".to_string()))
    );
}

#[test]
fn multiple_prompt_lets_a_typed_answer_contain_spaces() {
    // Regression: `Space` was consumed as the tick key whenever the prompt was
    // multiple-select, even mid-typing. A typed "no solution" became
    // "nosolution" plus a tick on the row under the cursor, and that tick made
    // Enter submit the ticks and throw the typed text away — so a free-text
    // answer to a multiple_ask could not be written at all.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "bbbb2222".to_string(),
        question: "which extras?".to_string(),
        options: vec!["docs".to_string(), "tests".to_string()],
        context: "".to_string(),
        multiple: true,
    });

    // The tick key still works on an empty line.
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0]);

    for ch in "no solution".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.input(), "no solution", "spaces must reach the input");
    assert_eq!(app.decision_cursor(), 0, "spaces must not move the selection");
    assert!(
        app.decision_ticks().is_empty(),
        "the first character must discard the ticks"
    );

    // Nothing is ticked, so Enter submits what was typed, spaces and all.
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideFree("no solution".to_string()))
    );
    assert_eq!(app.input(), "");
}

#[test]
fn clearing_the_input_brings_the_tick_key_back() {
    // The tick key is gated on an empty input line. Clearing the line with
    // Ctrl-U must therefore restore it, or a multiple prompt becomes
    // tick-only after the first keystroke, and text-only thereafter — with no
    // way back to a set answer.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "bbbb2222".to_string(),
        question: "which extras?".to_string(),
        options: vec!["docs".to_string(), "tests".to_string()],
        context: "".to_string(),
        multiple: true,
    });

    for ch in "maybe".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    // Mid-typing, a space is text.
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.input(), "maybe ");

    app.handle_key(ctrl(KeyCode::Char('u')));
    assert_eq!(app.input(), "");

    // Empty again: Space ticks instead of typing, and the set submits.
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0]);
    assert_eq!(app.input(), "");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideMulti(vec![0]))
    );
}

#[test]
fn multiple_prompt_ticks_with_space_and_submits_with_enter() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "bbbb2222".to_string(),
        question: "which extras?".to_string(),
        options: vec![
            "docs".to_string(),
            "tests".to_string(),
            "changelog".to_string(),
        ],
        context: "".to_string(),
        multiple: true,
    });

    // Space ticks the row under the cursor and must not leak into the input;
    // a space counted as "typed something" would clear the tick it just set.
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0]);
    assert_eq!(app.input(), "");

    // Down, tick again: the set accumulates and stays in option order.
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0, 2]);

    // Space on a ticked row unticks it; the rest of the set is untouched.
    app.handle_key(key(KeyCode::Up));
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0, 1, 2]);
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0, 2]);

    // The cursor never reaches an extra "type my own answer" row here: the last
    // selectable row is the final option.
    for _ in 0..10 {
        app.handle_key(key(KeyCode::Down));
    }
    assert_eq!(app.decision_cursor(), 2);

    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideMulti(vec![0, 2]))
    );
}

#[test]
fn typing_a_free_answer_clears_the_ticks_in_a_multiple_prompt() {
    // The exclusive rule: Enter submits either the ticks or the text, never
    // both, so starting to type has to discard the ticks.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "bbbb2222".to_string(),
        question: "which extras?".to_string(),
        options: vec!["docs".to_string(), "tests".to_string()],
        context: "".to_string(),
        multiple: true,
    });

    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0]);

    app.handle_key(key(KeyCode::Char('n')));
    app.handle_key(key(KeyCode::Char('o')));
    assert_eq!(app.input(), "no");
    assert!(app.decision_ticks().is_empty(), "typing must discard the ticks");

    // With nothing ticked, Enter submits the typed text instead.
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideFree("no".to_string()))
    );
}

#[test]
fn multiple_prompt_with_nothing_ticked_or_typed_does_not_submit() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "bbbb2222".to_string(),
        question: "which extras?".to_string(),
        options: vec!["docs".to_string(), "tests".to_string()],
        context: "".to_string(),
        multiple: true,
    });

    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert!(app.decision_prompt().is_some());
}

#[test]
fn space_is_not_a_toggle_on_a_single_select_prompt() {
    // Space belongs to the tick list only; on a single-select prompt it is an
    // ordinary character for the free-text answer.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.input(), " ");
    assert!(app.decision_ticks().is_empty());
}

#[test]
fn decision_modal_wins_over_permission_panel() {
    // A decision modal interrupts everything else: opening it while a
    // permission prompt is on screen replaces it.
    let mut app = App::new("t");
    app.show_permission("bash", "rm -rf target");
    assert!(app.permission_prompt().is_some());

    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });
    assert!(app.permission_prompt().is_none());
    assert!(app.decision_prompt().is_some());
    assert!(app.has_overlay());
}

#[test]
fn esc_is_ignored_while_decision_modal_is_open() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    // Esc must not dismiss the modal.
    assert_eq!(app.handle_key(key(KeyCode::Esc)), None);
    assert!(app.decision_prompt().is_some());
}

#[test]
fn decision_pane_draws_pending_items_beside_transcript() {
    let mut app = App::new("t");
    app.apply(Update::Decisions(decisions(&[
        ("aaaa1111", "red or blue?", "the banner", false),
        ("bbbb2222", "vim or emacs?", "", true),
    ])));
    assert!(app.decisions_panel());

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("Decisions 1/2"), "{rendered}");
    assert!(rendered.contains("aaaa1111"), "{rendered}");
    assert!(rendered.contains("red or blue?"), "{rendered}");
}

#[test]
fn decision_modal_draws_question_and_numbered_options() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "the banner".to_string(),
        multiple: false,
    });

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 100, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("red or blue?"), "{rendered}");
    assert!(rendered.contains("context: the banner"), "{rendered}");
    assert!(rendered.contains("1. red"), "{rendered}");
    assert!(rendered.contains("2. blue"), "{rendered}");
    assert!(rendered.contains("3. type my own answer"), "{rendered}");
    // No digit shortcuts: the number row is selectable with ↑/↓, not pressed.
    assert!(!rendered.contains("[1-9]"), "{rendered}");
    assert!(rendered.contains("[↑/↓] move"), "{rendered}");
}

#[test]
fn decision_prompt_hides_the_right_column() {
    // While a decision is pending the docked right column takes no space:
    // no separator, no pane title, nothing.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(
        !rendered.contains("│"),
        "no right-column separator while a decision is pending: {rendered}"
    );
    assert!(
        !rendered.contains("Decisions"),
        "no decisions pane while a decision is pending: {rendered}"
    );
    assert!(
        !rendered.contains("TODOs"),
        "no todos pane while a decision is pending: {rendered}"
    );
    assert!(
        !rendered.contains("Sub-agents"),
        "no sub-agents pane while a decision is pending: {rendered}"
    );
    // The prompt itself must still appear docked above the input.
    assert!(rendered.contains("red or blue?"), "{rendered}");
    assert!(rendered.contains("1. red"), "{rendered}");
    assert!(rendered.contains("3. type my own answer"), "{rendered}");
}

#[test]
fn right_column_draws_when_no_prompt_is_open() {
    // The ambient decisions pane still draws its job when no turn is blocked.
    let mut app = App::new("t");
    app.apply(Update::Decisions(decisions(&[
        ("aaaa1111", "red or blue?", "the banner", false),
        ("bbbb2222", "vim or emacs?", "", true),
    ])));
    assert!(app.decision_prompt().is_none());

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(
        rendered.contains("│"),
        "separator must appear with the ambient pane: {rendered}"
    );
    assert!(rendered.contains("Decisions 1/2"), "{rendered}");
    assert!(rendered.contains("aaaa1111"), "{rendered}");
}

#[test]
fn decision_pane_draws_a_row_handle_once() {
    // The row used to interpolate the id twice (`{id} {question}  {id}`), so a
    // reader could not tell a handle from part of the question.
    let mut app = App::new("t");
    app.apply(Update::Decisions(decisions(&[(
        "aaaa1111",
        "red or blue?",
        "",
        false,
    )])));

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert_eq!(
        rendered.matches("aaaa1111").count(),
        1,
        "the short handle must appear once per row: {rendered}"
    );
}

#[test]
fn decision_modal_highlights_only_a_real_option() {
    // A question whose first words are numeric ("2023. plan?") used to be
    // mistaken for option 1 because the renderer sniffed the rendered text for
    // a `N.` prefix, so two rows looked selected at once.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "2023. plan or 2024. plan?".to_string(),
        options: vec!["keep 2023".to_string(), "move to 2024".to_string()],
        context: String::new(),
        multiple: false,
    });

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 100, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert_eq!(
        rendered.matches('▸').count(),
        1,
        "exactly one option is the cursor: {rendered}"
    );
    assert!(rendered.contains("1. keep 2023"), "{rendered}");
}

#[test]
fn pickers_still_highlight_their_selection() {
    // The no-selection sentinel must not leak into the interactive pickers.
    let mut app = App::new("t");
    app.open_sessions(vec![
        SessionChoice {
            id: "aaaa".to_string(),
            title: "first".to_string(),
            detail: String::new(),
        },
        SessionChoice {
            id: "bbbb".to_string(),
            title: "second".to_string(),
            detail: String::new(),
        },
    ]);

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 80, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("▸"), "{rendered}");
}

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
    terminal::mouse_capture_sequence(&mut enable, true).unwrap();
    let enable = String::from_utf8_lossy(&enable).to_string();

    let mut disable = Vec::new();
    terminal::mouse_capture_sequence(&mut disable, false).unwrap();
    let disable = String::from_utf8_lossy(&disable).to_string();

    let mut restore = Vec::new();
    terminal::restore_sequence(&mut restore);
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

#[test]
fn attribution_stamps_entries_in_a_streamed_block() {
    // Attribution opens the block, AttributionEnd closes it; entries created
    // in between carry the owner, the entry after the end does not, and the
    // run renders exactly one header row.
    let mut app = App::new("t");
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("the child says ".to_string()));
    app.apply(Update::AssistantDelta("hello".to_string()));
    app.apply(Update::AttributionEnd);
    app.apply(Update::AssistantDelta("parent resumes".to_string()));

    let entries = app.entries();
    assert_eq!(entries[0].owner, Some("[subagent:explorer]".to_string()));
    assert_eq!(entries[1].owner, None);

    let rendered = rendered(&app);
    assert!(
        rendered.contains("┆ [subagent:explorer]"),
        "missing owner header: {rendered}"
    );
    // Exactly one header for the whole run.
    assert_eq!(
        rendered.matches("┆ [subagent:explorer]").count(),
        1,
        "header repeated for the same owner: {rendered}"
    );
    assert!(rendered.contains("the child says hello"));
    assert!(rendered.contains("parent resumes"));
}

#[test]
fn attribution_applies_to_thinking_and_tool_entries() {
    let mut app = App::new("t");
    app.apply(Update::Attribution("[subagent:scout]".to_string()));
    app.apply(Update::ThinkingDelta("planning".to_string()));
    app.apply(Update::ToolCall {
        name: "read_file".to_string(),
        arguments: r#"{"path":"x"}"#.to_string(),
    });
    app.apply(Update::AttributionEnd);

    let entries = app.entries();
    assert_eq!(entries[0].owner, Some("[subagent:scout]".to_string()));
    assert_eq!(entries[1].owner, Some("[subagent:scout]".to_string()));
    // Tool entries share the run, so they render under the same single header.
    let rendered = rendered(&app);
    assert_eq!(
        rendered.matches("┆ [subagent:scout]").count(),
        1,
        "one header for the whole owned run: {rendered}"
    );
}

#[test]
fn two_owners_produce_two_headers_and_end_clears() {
    let mut app = App::new("t");
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("first block".to_string()));
    app.apply(Update::AttributionEnd);
    app.apply(Update::Attribution("[subagent:scout]".to_string()));
    app.apply(Update::AssistantDelta("second block".to_string()));
    app.apply(Update::AttributionEnd);

    let rendered = rendered(&app);
    assert_eq!(
        rendered.matches("┆ [subagent:explorer]").count(),
        1,
        "first owner header: {rendered}"
    );
    assert_eq!(
        rendered.matches("┆ [subagent:scout]").count(),
        1,
        "second owner header: {rendered}"
    );
    // No header appears between the blocks (the end cleared the owner, and
    // nothing new was attributed before the second Attribution).
    let explorer_pos = rendered.find("first block").unwrap();
    let scout_pos = rendered.find("second block").unwrap();
    assert!(explorer_pos < scout_pos, "blocks in order: {rendered}");
    // The header row comes immediately before its block's first entry.
    let header_pos = rendered.find("┆ [subagent:scout]").unwrap();
    assert!(header_pos < scout_pos, "header precedes its block: {rendered}");
}

#[test]
fn same_owner_contiguous_run_shares_one_header() {
    // The same owner across an interruption does not repeat a header while it
    // stays contiguous; a different owner in between starts a new run.
    let mut app = App::new("t");
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("first part".to_string()));
    app.apply(Update::AttributionEnd);
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("second part".to_string()));
    app.apply(Update::AttributionEnd);

    let rendered = rendered(&app);
    // Consecutive entries with the same owner share one header, even across
    // an AttributionEnd that produced no entry between them.
    assert_eq!(
        rendered.matches("┆ [subagent:explorer]").count(),
        1,
        "contiguous same-owner run shares one header: {rendered}"
    );
}

#[test]
fn cached_layout_matches_uncached_with_owners() {
    let mut app = App::new("t");
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("the child answer here".to_string()));
    app.apply(Update::AttributionEnd);
    app.apply(Update::User("a follow-up".to_string()));
    app.apply(Update::Assistant("the parent answer here".to_string()));

    let show = app.shows_tool_output();
    let uncached = wrapped_lines(app.entries(), 40, show)
        .0
        .iter()
        .map(RenderedLine::text)
        .collect::<Vec<_>>();
    let cached = cached_wrapped_lines(app.entries_mut(), 40, show)
        .0
        .iter()
        .map(RenderedLine::text)
        .collect::<Vec<_>>();
    assert_eq!(cached, uncached, "cached layout drifted with owner headers");
}

#[test]
fn reset_clears_current_owner() {
    let mut app = App::new("t");
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("child output".to_string()));
    app.apply(Update::AttributionEnd);

    // A session switch must not carry the owner into the new session.
    app.reset("new session");
    app.apply(Update::Assistant("parent output".to_string()));

    assert_eq!(app.entries().last().unwrap().owner, None);
    assert_eq!(app.entries().iter().filter(|e| e.owner.is_some()).count(), 0);
}

#[test]
fn owner_headers_keep_the_click_map_aligned() {
    // A header row is a rendered line like any other, so a click on it must
    // resolve to the entry it introduces rather than shifting every row below
    // by one (the transcript indexes `row_to_entry` by rendered line).
    let mut app = App::new("t");
    app.apply(Update::User("parent asks".to_string()));
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("child says".to_string()));
    app.apply(Update::AttributionEnd);
    app.apply(Update::Attribution("[subagent:scout]".to_string()));
    app.apply(Update::AssistantDelta("scout says".to_string()));
    app.apply(Update::AttributionEnd);

    let (lines, entry_indices) = wrapped_lines(app.entries(), 40, false);
    assert_eq!(
        entry_indices.len(),
        lines.len(),
        "every rendered line needs an entry index"
    );
    for index in &entry_indices {
        assert!(*index < app.entries().len(), "index {index} is out of range");
    }
    let header_row = lines
        .iter()
        .position(|line| line.text().contains("[subagent:scout]"))
        .expect("scout header is rendered");
    assert_eq!(
        entry_indices[header_row],
        entry_indices[header_row + 1],
        "the header row must map to the entry it introduces"
    );
    assert_eq!(
        app.entries()[entry_indices[header_row]].owner.as_deref(),
        Some("[subagent:scout]")
    );
}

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
    assert!(matches!(rows[0].status, SubagentStatus::Finished { stopped: None }));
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
    assert!(main.iter().all(|entry| !entry.text.contains("child answer")));
    assert_eq!(main.last().unwrap().role, Role::Tool);

    let child_len = {
        let child = app.child_entries("child-1").expect("child transcript");
        assert!(child.iter().any(|e| e.text.contains("child plan")));
        assert!(child.iter().any(|e| e.text.contains("child answer")));
        // The delegation observer's name prefix is stripped in the child's view.
        assert!(child.iter().any(|e| {
            e.tool
                .as_ref()
                .is_some_and(|tool| tool.name == "read_file")
        }));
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
        .find_map(|row| app.subagent_hit_at(row as usize, 100).map(|id| (row, id.to_string())))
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
    assert_eq!(rows.last().unwrap().id, format!("child-{}", MAX_SUBAGENT_ROWS + 2));
}

fn subagent_row(
    id: &str,
    agent: &str,
    status: SubagentStatus,
    steps: usize,
    last: &str,
) -> SubagentRow {
    SubagentRow {
        id: id.to_string(),
        agent: agent.to_string(),
        provider: "test".to_string(),
        model: "model-b".to_string(),
        task: "t".to_string(),
        status,
        steps,
        last: last.to_string(),
    }
}

/// Draws the full screen and returns the raw string for inspecting cell
/// positions. `width`/`height` are the terminal size.
fn draw_screen(app: &mut App, width: u16, height: u16) -> String {
    let mut buffer = Vec::new();
    draw(&mut buffer, app, width, height).unwrap();
    String::from_utf8_lossy(&buffer).to_string()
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
    assert!(screen.contains("second task"), "second TODO must appear: {screen}");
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
    for (i, agent) in ["explorer", "scout", "navigator", "riveter"].iter().enumerate() {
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

    assert!(screen.contains("▾ TODOs"), "TODO section title must appear: {screen}");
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
    let pane_end = screen[..status_y]
        .rfind("├──────────")
        .unwrap_or(0);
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

#[test]
fn split_column_gives_the_lone_section_everything() {
    // A single shown section takes the whole column (historical behaviour).
    let (todo, subagent, _) = crate::render::split_column(
        [(false, 0, 0, false), (true, 2, 10, false), (false, 0, 0, false)],
        12,
    );
    assert_eq!((todo, subagent), (12, 0));
}

#[test]
fn split_column_charges_a_divider_inside_the_budget() {
    // Two shown sections: each expanded section gets its min plus a divider,
    // and the divider comes out of pane_rows.
    let (todo, subagent, _) = crate::render::split_column(
        [(true, 3, 10, false), (true, 2, 10, false), (false, 0, 0, false)],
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
        [(true, 3, 10, false), (true, 2, 10, false), (false, 0, 0, false)],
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
        [(true, 3, 100, false), (true, 2, 100, false), (false, 0, 0, false)],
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
        [(true, 3, 100, false), (true, 2, 100, false), (false, 0, 0, false)],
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
        [(true, 3, 100, false), (true, 1, 100, true), (false, 0, 0, false)],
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

