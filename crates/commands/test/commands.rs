//! Unit tests for `commands`.

use super::*;

#[test]
fn parses_known_commands_and_toggle_values() {
    assert_eq!(Command::parse("/compact"), Some(Command::Compact));
    assert_eq!(Command::parse("/rewind"), Some(Command::Rewind));
    assert_eq!(Command::parse("/init"), Some(Command::Init));
    assert_eq!(Command::parse("/history"), Some(Command::History));
    assert_eq!(Command::parse("/sessions"), Some(Command::Sessions));
    assert_eq!(Command::parse("/review"), Some(Command::Review(None)));
    assert_eq!(
        Command::parse("/review src/main.rs"),
        Some(Command::Review(Some("src/main.rs".to_string())))
    );
    assert_eq!(
        Command::parse("/skill"),
        Some(Command::Skill(SkillSubcommand::List))
    );
    assert_eq!(
        Command::parse("/skill list"),
        Some(Command::Skill(SkillSubcommand::List))
    );
    assert_eq!(
        Command::parse("/skill find-skills"),
        Some(Command::Skill(SkillSubcommand::Show("find-skills".to_string())))
    );
    assert_eq!(
        Command::parse("/skill:find-skills"),
        Some(Command::Skill(SkillSubcommand::Show("find-skills".to_string())))
    );
    assert_eq!(
        Command::parse("/skill:find-skills edit"),
        Some(Command::Skill(SkillSubcommand::Edit("find-skills".to_string())))
    );
    assert_eq!(
        Command::parse("/skill:find-skills remove"),
        Some(Command::Skill(SkillSubcommand::Remove("find-skills".to_string())))
    );
    assert_eq!(
        Command::parse("/skill find-skills edit"),
        Some(Command::Skill(SkillSubcommand::Edit("find-skills".to_string())))
    );
    assert_eq!(
        Command::parse("/skill:find-skills bogus"),
        Some(Command::Skill(SkillSubcommand::Unknown(
            "find-skills".to_string()
        )))
    );
    // `/skill:list` also lists rather than looking for a skill named "list".
    assert_eq!(
        Command::parse("/skill:list"),
        Some(Command::Skill(SkillSubcommand::List))
    );
    // `/skill list` with a trailing verb treats "list" as a skill name.
    assert_eq!(
        Command::parse("/skill list remove"),
        Some(Command::Skill(SkillSubcommand::Remove("list".to_string())))
    );
    assert_eq!(Command::parse("/new"), Some(Command::New));
    assert_eq!(Command::parse("/help"), Some(Command::Help));
    assert_eq!(Command::parse("/provider"), Some(Command::Provider));
    assert_eq!(Command::parse("/models"), Some(Command::Models));
    assert_eq!(
        Command::parse("/stream"),
        Some(Command::Stream(ToggleArg::Toggle))
    );
    assert_eq!(
        Command::parse("/stream on"),
        Some(Command::Stream(ToggleArg::On))
    );
    for value in ["on", "true", "1"] {
        assert_eq!(
            Command::parse(&format!("/stream {}", value)),
            Some(Command::Stream(ToggleArg::On))
        );
    }
    for value in ["off", "false", "0"] {
        assert_eq!(
            Command::parse(&format!("/stream {}", value)),
            Some(Command::Stream(ToggleArg::Off))
        );
    }
    assert_eq!(
        Command::parse("/stream maybe"),
        Some(Command::Stream(ToggleArg::Invalid("maybe".to_string())))
    );
    // `/mouse` mirrors `/stream`: it shares `parse_toggle`, so every accepted
    // spelling is the same for both.
    assert_eq!(
        Command::parse("/mouse"),
        Some(Command::Mouse(ToggleArg::Toggle))
    );
    for value in ["on", "true", "1"] {
        assert_eq!(
            Command::parse(&format!("/mouse {}", value)),
            Some(Command::Mouse(ToggleArg::On))
        );
    }
    for value in ["off", "false", "0"] {
        assert_eq!(
            Command::parse(&format!("/mouse {}", value)),
            Some(Command::Mouse(ToggleArg::Off))
        );
    }
    assert_eq!(
        Command::parse("/mouse maybe"),
        Some(Command::Mouse(ToggleArg::Invalid("maybe".to_string())))
    );
    assert_eq!(
        Command::parse("/nope"),
        Some(Command::Unknown("/nope".to_string()))
    );
    assert_eq!(Command::parse("hello"), None);
}

#[test]
fn skill_names_must_not_escape_the_skills_directory() {
    for bad in ["../etc", "a/b", "", "."] {
        assert!(
            skill_path(bad).is_err(),
            "skill_path accepted unsafe name {bad:?}"
        );
    }
    assert!(skill_path("find-skills").unwrap().ends_with("find-skills/SKILL.md"));
}

#[test]
fn skill_description_reads_front_matter() {
    let content = "---\nname: demo\ndescription: Does the thing\n---\n\n# Demo\n";
    assert_eq!(skill_description(content), "Does the thing");
    assert_eq!(
        skill_description("---\ndescription: \"Quoted thing\"\n---\n"),
        "Quoted thing"
    );
    assert_eq!(skill_description("# no front matter\n"), "");
    assert_eq!(skill_description("---\nname: demo\n---\n"), "");
}

#[test]
fn ambiguous_skill_names_are_reported_with_candidates() {
    let report = skill_report(&SkillSubcommand::Unknown("thing".to_string()));
    match report {
        SkillReport::Error(text) => assert!(text.contains("edit|remove"), "{text}"),
        other => panic!("expected an error, got {other:?}"),
    }
}

#[test]
fn skills_text_handles_an_empty_list() {
    let text = skills_text(&[]);
    assert!(text.contains("No skills installed"), "{text}");
    let text = skills_text(&[SkillInfo {
        name: "find-skills".to_string(),
        description: "Discovers skills".to_string(),
    }]);
    assert!(text.contains("find-skills"));
    assert!(text.contains("Discovers skills"));
}

#[test]
fn parses_agent_subcommands() {
    assert_eq!(
        Command::parse("/agents"),
        Some(Command::Agent(AgentSubcommand::List))
    );
    assert_eq!(
        Command::parse("/agents code-reviewer"),
        Some(Command::Agent(AgentSubcommand::Activate(
            "code-reviewer".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/agents add code-reviewer"),
        Some(Command::Agent(AgentSubcommand::Add(
            "code-reviewer".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/agents remove code-reviewer"),
        Some(Command::Agent(AgentSubcommand::Remove(
            "code-reviewer".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/agents show code-reviewer"),
        Some(Command::Agent(AgentSubcommand::Show(
            "code-reviewer".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/agents edit code-reviewer"),
        Some(Command::Agent(AgentSubcommand::Edit(
            "code-reviewer".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/agents add"),
        Some(Command::Agent(AgentSubcommand::Unknown(
            "/agents add <name>".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/agents unknown-subcommand"),
        Some(Command::Agent(AgentSubcommand::Activate(
            "unknown-subcommand".to_string()
        )))
    );
}

#[test]
fn help_text_lists_every_command() {
    let help = help_text();
    for spec in COMMANDS {
        assert!(help.contains(spec.name), "{} missing from {}", spec.name, help);
    }
    assert!(help.contains("/init"));
    assert!(help.contains("/stream [on|off]"));
    assert!(help.starts_with("Commands:\n  "));
    assert_eq!(help.lines().count(), COMMANDS.len() + 1);
    assert!(help.lines().any(|line| {
        line.contains("/agents [<name>|add|remove|show|edit]")
            && line.contains("manage and switch assistant agents")
    }));
}

#[test]
fn handle_returns_provider_and_models_for_the_binary() {
    // `Store::open_in_memory` is only compiled for the store crate's own tests,
    // so use a unique temp database instead.
    let path = std::env::temp_dir().join(format!(
        "my-rust-harness-commands-test-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut store = Store::open(&path).unwrap();
    let session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "test-model",
            cwd: "/tmp",
            system_prompt: "You are a test.",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..store::NewSession::default()
        })
        .unwrap();
    let mut options = SessionOptions::default();
    let history = Vec::new();
    assert_eq!(
        handle("/provider", &mut options, &mut store, &session, &history).unwrap(),
        Handled::Provider
    );
    assert_eq!(
        handle("/models", &mut options, &mut store, &session, &history).unwrap(),
        Handled::Models
    );
    drop(store);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }
}

/// Opens a throwaway database with one session, for tests that need `handle`.
fn temp_store_and_session() -> (Store, store::Session, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!(
        "my-rust-harness-commands-test-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut store = Store::open(&path).unwrap();
    let session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "test-model",
            cwd: "/tmp",
            system_prompt: "You are a test.",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..store::NewSession::default()
        })
        .unwrap();
    (store, session, path)
}

fn remove_db(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }
}

#[test]
fn mouse_command_is_tui_only_in_the_repl() {
    let (mut store, session, path) = temp_store_and_session();
    let mut options = SessionOptions::default();
    let history = Vec::new();

    // The REPL hands the mouse to the terminal for its whole lifetime, so the
    // command must explain itself rather than pretend to toggle anything.
    for input in ["/mouse", "/mouse off", "/mouse on"] {
        assert_eq!(
            handle(input, &mut options, &mut store, &session, &history).unwrap(),
            Handled::Done,
            "{input} should be a no-op in the REPL"
        );
    }

    drop(store);
    remove_db(&path);
}

#[test]
fn thinking_is_toggled_by_a_key_not_a_command() {
    assert_eq!(
        Command::parse("/thinking"),
        Some(Command::Unknown("/thinking".to_string()))
    );
}

#[test]
fn identifies_commands_and_quit() {
    assert!(is_command("/history"));
    assert!(!is_command("history"));
    for input in ["/quit", "/QUIT", "/Quit"] {
        assert!(is_exit(input), "{input} should quit");
    }
    assert!(!is_exit("/quit now"));
    // Bare `exit` is a normal prompt now; only the slash command quits.
    assert!(!is_exit("exit"));
    assert!(!is_exit("/exit"));
}

#[test]
fn memory_command_parses_list_and_remove() {
    assert_eq!(
        Command::parse("/memory"),
        Some(Command::Memory(MemoryAction::List))
    );
    assert_eq!(
        Command::parse("/memory list"),
        Some(Command::Memory(MemoryAction::List))
    );
    assert_eq!(
        Command::parse("/memory remove abc123"),
        Some(Command::Memory(MemoryAction::Remove("abc123".to_string())))
    );
    // `remove` without an id is not a removal: show the list instead of failing,
    // because the user almost certainly wanted to see the ids.
    assert_eq!(
        Command::parse("/memory remove"),
        Some(Command::Memory(MemoryAction::List))
    );
}

#[test]
fn memory_command_parses_edit_and_path() {
    // An edited body contains spaces, so everything after the id is the new text.
    assert_eq!(
        Command::parse("/memory edit abc123 the build is quiet now"),
        Some(Command::Memory(MemoryAction::Edit(
            "abc123".to_string(),
            "the build is quiet now".to_string()
        )))
    );
    // An id with no text cannot be a write: it opens the file in an editor instead
    // of blanking a fact the user cannot see from the prompt.
    assert_eq!(
        Command::parse("/memory edit abc123"),
        Some(Command::Memory(MemoryAction::EditFile("abc123".to_string())))
    );
    assert_eq!(
        Command::parse("/memory path"),
        Some(Command::Memory(MemoryAction::Path))
    );
    // An unknown word still lists, so a typo shows the ids rather than an error.
    assert_eq!(
        Command::parse("/memory edit"),
        Some(Command::Memory(MemoryAction::List))
    );
}

#[test]
fn dream_command_parses() {
    assert_eq!(Command::parse("/dream"), Some(Command::Dream));
}

#[test]
fn new_commands_appear_in_help_and_the_palette() {
    // `COMMANDS` feeds both `/help` and the TUI palette, so a spec that is missing
    // means a command nobody can discover.
    for name in ["/memory", "/dream", "/mouse"] {
        assert!(
            COMMANDS.iter().any(|spec| spec.name == name),
            "{name} is missing from COMMANDS"
        );
        assert!(help_text().contains(name), "{name} is missing from /help");
    }
}
