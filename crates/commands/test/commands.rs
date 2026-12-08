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
        Some(Command::Skill(SkillSubcommand::Invoke(
            "find-skills".to_string(),
            "bogus".to_string()
        )))
    );
    // Anything after the name that is not a management verb is a *task*: the
    // whole remainder, verbatim, because it becomes a prompt.
    assert_eq!(
        Command::parse("/skill:review check the diff of @src/main.rs"),
        Some(Command::Skill(SkillSubcommand::Invoke(
            "review".to_string(),
            "check the diff of @src/main.rs".to_string()
        )))
    );
    // A task keeps its internal spacing: a model reads the line breaks.
    assert_eq!(
        Command::parse("/skill:review  fix\nthe   tests"),
        Some(Command::Skill(SkillSubcommand::Invoke(
            "review".to_string(),
            "fix\nthe   tests".to_string()
        )))
    );
    // The space form works the same way.
    assert_eq!(
        Command::parse("/skill review fix the tests"),
        Some(Command::Skill(SkillSubcommand::Invoke(
            "review".to_string(),
            "fix the tests".to_string()
        )))
    );
    // A verb only wins when it is the last word: a task may start with one.
    assert_eq!(
        Command::parse("/skill:design remove the unused column"),
        Some(Command::Skill(SkillSubcommand::Invoke(
            "design".to_string(),
            "remove the unused column".to_string()
        )))
    );
    // `show`, `use` and `load` are aliases of Show.
    assert_eq!(
        Command::parse("/skill:design show"),
        Some(Command::Skill(SkillSubcommand::Show("design".to_string())))
    );
    assert_eq!(
        Command::parse("/skill:design use"),
        Some(Command::Skill(SkillSubcommand::Show("design".to_string())))
    );
    assert_eq!(
        Command::parse("/skill:design load"),
        Some(Command::Skill(SkillSubcommand::Show("design".to_string())))
    );
    // Any other trailing word is a task, not an error: a skill named in a
    // command followed by words is the invocation this command exists for.
    assert_eq!(
        Command::parse("/skill:design bogus"),
        Some(Command::Skill(SkillSubcommand::Invoke(
            "design".to_string(),
            "bogus".to_string()
        )))
    );
    // Verbs are case-insensitive, so a shouted verb is not an error.
    assert_eq!(
        Command::parse("/skill:design SHOW"),
        Some(Command::Skill(SkillSubcommand::Show("design".to_string())))
    );
    assert_eq!(
        Command::parse("/skill:Find-Skills REMOVE"),
        Some(Command::Skill(SkillSubcommand::Remove(
            "Find-Skills".to_string()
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
    // `/memorize` carries the rest of the line verbatim: the task decides which
    // terms the gather stage searches for, so its spacing must survive.
    assert_eq!(
        Command::parse("/memorize  the bwrap fix "),
        Some(Command::Memorize("the bwrap fix".to_string()))
    );
    assert_eq!(
        Command::parse("/memorize tidy up:\nmemory"),
        Some(Command::Memorize("tidy up:\nmemory".to_string()))
    );
    // A bare `/memorize` is parsed rather than rejected, so `handle` can print the
    // usage instead of the line looking like a prompt.
    assert_eq!(
        Command::parse("/memorize"),
        Some(Command::Memorize(String::new()))
    );
    assert_eq!(Command::parse("/clear"), Some(Command::Clear));
    assert_eq!(Command::parse("/new"), Some(Command::New));
    assert_eq!(Command::parse("/help"), Some(Command::Help));
    assert_eq!(Command::parse("/provider"), Some(Command::Provider));
    assert_eq!(Command::parse("/models"), Some(Command::Models));
    // `/decide <n>`: `n` is the option number of the pending question, so the
    // parse must keep it verbatim and treat "no number" as "show what's pending".
    assert_eq!(Command::parse("/decide 2"), Some(Command::Decide(2)));
    assert_eq!(Command::parse("/decide"), Some(Command::Decide(0)));
    assert_eq!(Command::parse("/decide two"), Some(Command::Decide(0)));
    assert_eq!(Command::parse("/decide 0"), Some(Command::Decide(0)));
    assert_eq!(
        Command::parse("/decide 3"),
        Some(Command::Decide(3)),
        "a trailing word must not turn the answer into a usage error"
    );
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
        Command::parse("/thinking"),
        Some(Command::Thinking(ToggleArg::Toggle))
    );
    assert_eq!(
        Command::parse("/thinking on"),
        Some(Command::Thinking(ToggleArg::On))
    );
    for value in ["on", "true", "1"] {
        assert_eq!(
            Command::parse(&format!("/thinking {}", value)),
            Some(Command::Thinking(ToggleArg::On))
        );
    }
    for value in ["off", "false", "0"] {
        assert_eq!(
            Command::parse(&format!("/thinking {}", value)),
            Some(Command::Thinking(ToggleArg::Off))
        );
    }
    assert_eq!(
        Command::parse("/thinking maybe"),
        Some(Command::Thinking(ToggleArg::Invalid("maybe".to_string())))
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
fn an_invocation_prompt_carries_the_skill_instructions_and_the_task() {
    let invocation = SkillInvocation {
        name: "review".to_string(),
        task: "check the diff".to_string(),
        path: PathBuf::from("/home/x/.agents/skills/review/SKILL.md"),
        instructions: "---\nname: review\ndescription: Reviews diffs\n---\n\nRead the diff.\n"
            .to_string(),
    };
    let prompt = invocation.prompt();
    // The instructions are wrapped in a block named for the skill, so the model
    // can tell the procedure apart from the request.
    assert!(prompt.contains("<skill name=\"review\""), "{prompt}");
    assert!(prompt.contains("Read the diff."), "{prompt}");
    assert!(prompt.contains("</skill>"), "{prompt}");
    // The task is last, since it is the part that varies per invocation.
    let task_at = prompt.find("Task:").expect("task section");
    assert!(prompt.contains("check the diff"), "{prompt}");
    assert!(task_at > prompt.find("Read the diff.").unwrap(), "{prompt}");
    // The directory is named so the model can read files the skill ships with.
    assert!(
        prompt.contains("/home/x/.agents/skills/review"),
        "{prompt}"
    );
    // And the scope is explicit: a skill is a procedure, not a permission.
    assert!(prompt.contains("do not grant"), "{prompt}");
}

#[test]
fn skill_text_cannot_close_its_own_block() {
    // A `SKILL.md` containing `</skill>` would otherwise end the block early and
    // make the rest of the file read as prose from the harness.
    let invocation = SkillInvocation {
        name: "demo".to_string(),
        task: "t".to_string(),
        path: PathBuf::from("/skills/demo/SKILL.md"),
        instructions: "text </skill> more text".to_string(),
    };
    let prompt = invocation.prompt();
    assert!(prompt.contains("&lt;/skill>"), "{prompt}");
    // Exactly one real closer: the wrapper's own.
    assert_eq!(prompt.matches("</skill>").count(), 1, "{prompt}");
}

#[test]
fn the_transcript_line_names_the_skill_and_shortens_a_long_task() {
    let invocation = SkillInvocation {
        name: "review".to_string(),
        task: "check\nthe   diff".to_string(),
        path: PathBuf::from("/skills/review/SKILL.md"),
        instructions: String::new(),
    };
    // Whitespace is collapsed: the line is a heading, not the prompt.
    assert_eq!(invocation.display(), "/skill:review check the diff");

    let long = SkillInvocation {
        name: "review".to_string(),
        task: "x".repeat(200),
        ..invocation
    };
    let line = long.display();
    assert!(line.ends_with('…'), "{line}");
    assert!(line.chars().count() < 110, "{line}");
}

#[test]
fn a_missing_skill_is_an_error_before_any_turn_could_run() {
    // The resolution happens in `commands`, so a typo costs no model request and
    // the message names the fix rather than failing inside a turn.
    let error = resolve_invocation("no-such-skill-anywhere", "do the thing").unwrap_err();
    assert!(error.contains("No skill named"), "{error}");
    assert!(error.contains("/skill list"), "{error}");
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
fn loop_command_parses_an_optional_iteration_cap() {
    assert_eq!(
        Command::parse("/loop fix the failing tests"),
        Some(Command::Loop(LoopRequest {
            task: "fix the failing tests".to_string(),
            max_iterations: DEFAULT_LOOP_ITERATIONS,
        }))
    );
    assert_eq!(
        Command::parse("/loop 3 fix the failing tests"),
        Some(Command::Loop(LoopRequest {
            task: "fix the failing tests".to_string(),
            max_iterations: 3,
        }))
    );
    // A number with no task is still parsed, so `handle` can print the usage
    // instead of treating "3" as a task nobody wants looped.
    assert_eq!(
        Command::parse("/loop 3"),
        Some(Command::Loop(LoopRequest {
            task: String::new(),
            max_iterations: 3,
        }))
    );
    // A task that starts with a number-and-letters token is not a cap.
    assert_eq!(
        Command::parse("/loop 3x flaky tests"),
        Some(Command::Loop(LoopRequest {
            task: "3x flaky tests".to_string(),
            max_iterations: DEFAULT_LOOP_ITERATIONS,
        }))
    );
    // The cap is clamped on both ends: zero would run no turn at all, and an
    // unbounded number could issue model requests unattended for hours.
    assert_eq!(
        Command::parse("/loop 0 do it").map(|command| match command {
            Command::Loop(request) => request.max_iterations,
            _ => panic!("expected /loop"),
        }),
        Some(1)
    );
    assert_eq!(
        Command::parse(&format!("/loop {} do it", MAX_LOOP_ITERATIONS + 99)).map(|command| {
            match command {
                Command::Loop(request) => request.max_iterations,
                _ => panic!("expected /loop"),
            }
        }),
        Some(MAX_LOOP_ITERATIONS)
    );
}

#[test]
fn loop_done_only_counts_on_the_last_line() {
    assert!(loop_is_done("All tests pass.\nLOOP_DONE"));
    // Models decorate markers with Markdown even when asked not to.
    assert!(loop_is_done("finished\n  **LOOP_DONE**  "));
    assert!(loop_is_done("`LOOP_DONE`"));
    // A plan that quotes the instruction must not end the run immediately.
    assert!(!loop_is_done(
        "I will finish with LOOP_DONE.\nThen I will run the tests."
    ));
    assert!(!loop_is_done("LOOP_DONE means finished"));
    assert!(!loop_is_done(""));
}

#[test]
fn loop_stuck_ignores_whitespace_and_case() {
    assert!(loop_is_stuck(Some("Still working."), "  still   WORKING. "));
    assert!(!loop_is_stuck(Some("Still working."), "Now the tests pass."));
    // The first answer has nothing to compare against.
    assert!(!loop_is_stuck(None, "Still working."));
}

#[test]
fn loop_continuation_names_the_iteration_and_the_marker() {
    let text = loop_continuation(2, 5);
    assert!(text.contains("[loop 2/5]"), "{text}");
    assert!(text.contains(LOOP_DONE), "{text}");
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
fn loop_requires_a_task_and_reaches_the_binary() {
    let (mut store, session, path) = temp_store_and_session();
    let mut options = SessionOptions::default();
    let history = Vec::new();

    // A bare `/loop` or a cap with no task is a usage error, not an empty turn.
    assert_eq!(
        handle("/loop", &mut options, &mut store, &session, &history).unwrap(),
        Handled::Done
    );
    assert_eq!(
        handle("/loop 3", &mut options, &mut store, &session, &history).unwrap(),
        Handled::Done
    );

    let request = LoopRequest {
        task: "make the build pass".to_string(),
        max_iterations: 4,
    };
    assert_eq!(
        handle("/loop 4 make the build pass", &mut options, &mut store, &session, &history)
            .unwrap(),
        Handled::Loop(request)
    );

    drop(store);
    remove_db(&path);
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
    for name in ["/memory", "/dream", "/mouse", "/loop", "/thinking"] {
        assert!(
            COMMANDS.iter().any(|spec| spec.name == name),
            "{name} is missing from COMMANDS"
        );
        assert!(help_text().contains(name), "{name} is missing from /help");
    }
}

#[test]
fn mcp_subcommands_parse_to_the_right_actions() {
    assert_eq!(
        Command::parse("/mcp search filesystem"),
        Some(Command::Mcp(McpAction::Search("filesystem".to_string())))
    );
    assert_eq!(
        Command::parse("/mcp inspect io.github.User/mcp-filesystem"),
        Some(Command::Mcp(McpAction::Inspect(
            "io.github.User/mcp-filesystem".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/mcp add io.github.User/mcp-filesystem"),
        Some(Command::Mcp(McpAction::Add {
            name: "io.github.User/mcp-filesystem".to_string(),
            global: false,
        }))
    );
    // `--global` may lead or trail, and the bare word works too: a flag is
    // normally written first, but `add <name> --global` is the natural mistake.
    for line in [
        "/mcp add --global fs-server",
        "/mcp add fs-server --global",
        "/mcp add global fs-server",
        "/mcp add fs-server global",
    ] {
        assert_eq!(
            Command::parse(line),
            Some(Command::Mcp(McpAction::Add {
                name: "fs-server".to_string(),
                global: true,
            })),
            "{line}"
        );
    }
    // `--project` is the default, and it overrides an earlier `--global`.
    assert_eq!(
        Command::parse("/mcp add --global fs-server --project"),
        Some(Command::Mcp(McpAction::Add {
            name: "fs-server".to_string(),
            global: false,
        }))
    );
    // A second positional is a usage error, not a silently dropped word.
    assert!(matches!(
        Command::parse("/mcp add fs-server extra"),
        Some(Command::Mcp(McpAction::Unknown(_)))
    ));
    assert_eq!(
        Command::parse("/mcp list"),
        Some(Command::Mcp(McpAction::List))
    );
    assert_eq!(
        Command::parse("/mcp remove fs-server"),
        Some(Command::Mcp(McpAction::Remove("fs-server".to_string())))
    );
}

#[test]
fn the_mcp_palette_offers_exactly_the_verbs_the_parser_accepts() {
    let names: Vec<&str> = subcommands("/mcp").iter().map(|verb| verb.name).collect();
    assert_eq!(names, vec!["search", "inspect", "add", "list", "remove"]);
    // Every completed verb must parse to a real action: a palette that offers a
    // word the command rejects is worse than no palette at all.
    for verb in subcommands("/mcp") {
        let line = if verb.arguments.is_empty() {
            format!("/mcp {}", verb.name)
        } else {
            format!("/mcp {} placeholder", verb.name)
        };
        assert!(
            !matches!(Command::parse(&line), Some(Command::Mcp(McpAction::Unknown(_)))),
            "{line} is offered by the palette but rejected by the parser"
        );
    }
    // A command whose arguments are free-form has no verb list to complete.
    assert!(subcommands("/agents").is_empty());
}

#[test]
fn bare_mcp_is_a_usage_error_not_a_prompt() {
    // Bare `/mcp` must not be treated as a normal prompt: it names the five
    // subcommands.
    assert_eq!(
        Command::parse("/mcp"),
        Some(Command::Mcp(McpAction::Unknown(
            "/mcp: missing subcommand. Usage: /mcp <search|inspect|add|list|remove> <name>"
                .to_string()
        )))
    );
    assert_eq!(
        Command::parse("/mcp bogus"),
        Some(Command::Mcp(McpAction::Unknown(
            "/mcp: unknown subcommand 'bogus'. Usage: /mcp <search|inspect|add|list|remove> <name>"
                .to_string()
        )))
    );
    // Missing required argument is a usage error.
    assert_eq!(
        Command::parse("/mcp search"),
        Some(Command::Mcp(McpAction::Unknown(
            "/mcp search <term>: missing search term".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/mcp add"),
        Some(Command::Mcp(McpAction::Unknown(
            "/mcp add <name> [--global]: missing server name".to_string()
        )))
    );
}

#[test]
fn mcp_appears_in_commands_and_help() {
    assert!(
        COMMANDS.iter().any(|spec| spec.name == "/mcp"),
        "/mcp is missing from COMMANDS"
    );
    let help = help_text();
    assert!(help.contains("/mcp"), "/mcp missing from /help: {help}");
    assert!(help.contains("search|inspect|add|list|remove"), "{help}");
}

#[test]
fn schedule_subcommands_parse_to_the_right_actions() {
    assert_eq!(
        Command::parse("/schedule"),
        Some(Command::Schedule(ScheduleAction::List))
    );
    assert_eq!(
        Command::parse("/schedule list"),
        Some(Command::Schedule(ScheduleAction::List))
    );
    assert_eq!(
        Command::parse("/schedule remove nightly"),
        Some(Command::Schedule(ScheduleAction::Remove("nightly".to_string())))
    );
    assert_eq!(
        Command::parse("/schedule enable nightly"),
        Some(Command::Schedule(ScheduleAction::Enable("nightly".to_string())))
    );
    assert_eq!(
        Command::parse("/schedule disable nightly"),
        Some(Command::Schedule(ScheduleAction::Disable(
            "nightly".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/schedule run nightly"),
        Some(Command::Schedule(ScheduleAction::Run("nightly".to_string())))
    );
}

#[test]
fn a_bare_schedule_add_takes_the_safe_defaults() {
    // `/schedule add <name>` must mean the job `--schedule-add <name>` means: the
    // dream pass, propose-only, daily. The defaults are applied by
    // `app::schedule::create`; this pins that nothing here invents a different one.
    assert_eq!(
        Command::parse("/schedule add nightly"),
        Some(Command::Schedule(ScheduleAction::Add {
            name: "nightly".to_string(),
            mode: None,
            every_minutes: None,
            task: None,
            rules_path: None,
        }))
    );
}

#[test]
fn schedule_add_reads_key_value_settings_in_any_order() {
    assert_eq!(
        Command::parse(
            "/schedule add review every=30 mode=apply rules=/tmp/rules.json \
             task=\"review the open TODOs\""
        ),
        Some(Command::Schedule(ScheduleAction::Add {
            name: "review".to_string(),
            mode: Some("apply".to_string()),
            every_minutes: Some(30),
            // The quoted value stays one setting rather than becoming four words.
            task: Some("review the open TODOs".to_string()),
            rules_path: Some(std::path::PathBuf::from("/tmp/rules.json")),
        }))
    );
    // Single quotes work too: a shell habit should not be a usage error.
    assert_eq!(
        Command::parse("/schedule add x task='do it'"),
        Some(Command::Schedule(ScheduleAction::Add {
            name: "x".to_string(),
            mode: None,
            every_minutes: None,
            task: Some("do it".to_string()),
            rules_path: None,
        }))
    );
}

#[test]
fn a_mistyped_schedule_setting_is_an_error_not_a_quiet_default() {
    // `every=30m` is the mistake a user makes, and silently creating a *daily* job
    // would be the worst possible answer. An unterminated quote is the same class:
    // the job would carry the first half of what was typed.
    for line in [
        "/schedule add x every=30m",
        "/schedule add x frequency=30",
        "/schedule add x 30",
        "/schedule add x task=\"unbalanced",
    ] {
        assert!(
            matches!(
                Command::parse(line),
                Some(Command::Schedule(ScheduleAction::Unknown(_)))
            ),
            "{line} should be a usage error"
        );
    }
    let Some(Command::Schedule(ScheduleAction::Unknown(message))) =
        Command::parse("/schedule add x every=30m")
    else {
        panic!("a non-numeric interval should be a usage error");
    };
    assert!(message.contains("minutes"), "{message}");

    // A missing name has to say how to write one.
    let Some(Command::Schedule(ScheduleAction::Unknown(message))) =
        Command::parse("/schedule add")
    else {
        panic!("bare `/schedule add` should be a usage error");
    };
    assert!(message.contains("mode=propose"), "{message}");
}

#[test]
fn a_nameless_schedule_verb_is_a_usage_error() {
    for line in [
        "/schedule remove",
        "/schedule enable",
        "/schedule disable",
        "/schedule run",
        "/schedule log",
    ] {
        let Some(Command::Schedule(ScheduleAction::Unknown(message))) = Command::parse(line) else {
            panic!("{line} should be a usage error");
        };
        assert!(message.contains("usage:"), "{line}: {message}");
    }
    assert!(matches!(
        Command::parse("/schedule bogus"),
        Some(Command::Schedule(ScheduleAction::Unknown(_)))
    ));
}

#[test]
fn schedule_log_counts_runs_and_defaults_to_ten() {
    assert_eq!(
        Command::parse("/schedule log nightly"),
        Some(Command::Schedule(ScheduleAction::Log {
            name: "nightly".to_string(),
            limit: DEFAULT_SCHEDULE_LOG_RUNS,
        }))
    );
    assert_eq!(
        Command::parse("/schedule log nightly 3"),
        Some(Command::Schedule(ScheduleAction::Log {
            name: "nightly".to_string(),
            limit: 3,
        }))
    );
    // A count no human meant is clamped instead of asking the store for 0 or 10^9.
    assert_eq!(
        Command::parse("/schedule log nightly 0"),
        Some(Command::Schedule(ScheduleAction::Log {
            name: "nightly".to_string(),
            limit: 1,
        }))
    );
    assert_eq!(
        Command::parse("/schedule log nightly 999999"),
        Some(Command::Schedule(ScheduleAction::Log {
            name: "nightly".to_string(),
            limit: 100,
        }))
    );
}

#[test]
fn the_schedule_palette_offers_exactly_the_verbs_the_parser_accepts() {
    let names: Vec<&str> = subcommands("/schedule").iter().map(|verb| verb.name).collect();
    assert_eq!(
        names,
        vec!["list", "add", "remove", "enable", "disable", "run", "log"]
    );
    // `run` needs a real name, not the placeholder: it has to resolve, and the
    // parser is where that starts.
    for verb in subcommands("/schedule") {
        let line = if verb.arguments.is_empty() {
            format!("/schedule {}", verb.name)
        } else {
            format!("/schedule {} placeholder", verb.name)
        };
        assert!(
            !matches!(
                Command::parse(&line),
                Some(Command::Schedule(ScheduleAction::Unknown(_)))
            ),
            "{line} is offered by the palette but rejected by the parser"
        );
    }
}

#[test]
fn schedule_appears_in_commands_and_help() {
    assert!(
        COMMANDS.iter().any(|spec| spec.name == "/schedule"),
        "/schedule is missing from COMMANDS"
    );
    let help = help_text();
    assert!(help.contains("/schedule"), "/schedule missing from /help: {help}");
    // The verbs have to be discoverable: nobody guesses `log` from `list`.
    for verb in ["list", "add", "remove", "enable", "disable", "run", "log"] {
        assert!(
            help.contains(verb),
            "{verb} missing from the /schedule usage: {help}"
        );
    }
}
