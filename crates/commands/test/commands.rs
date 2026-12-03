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
    assert_eq!(Command::parse("/skill"), Some(Command::Skill("".to_string())));
    assert_eq!(
        Command::parse("/skill find-skills"),
        Some(Command::Skill("find-skills".to_string()))
    );
    assert_eq!(
        Command::parse("/skill:find-skills"),
        Some(Command::Skill("find-skills".to_string()))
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
    assert_eq!(
        Command::parse("/nope"),
        Some(Command::Unknown("/nope".to_string()))
    );
    assert_eq!(Command::parse("hello"), None);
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
