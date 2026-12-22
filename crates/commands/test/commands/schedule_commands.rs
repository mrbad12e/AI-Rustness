use super::*;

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
        Some(Command::Schedule(ScheduleAction::Remove(
            "nightly".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/schedule enable nightly"),
        Some(Command::Schedule(ScheduleAction::Enable(
            "nightly".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/schedule disable nightly"),
        Some(Command::Schedule(ScheduleAction::Disable(
            "nightly".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/schedule run nightly"),
        Some(Command::Schedule(ScheduleAction::Run(
            "nightly".to_string()
        )))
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
    let Some(Command::Schedule(ScheduleAction::Unknown(message))) = Command::parse("/schedule add")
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
    let names: Vec<&str> = subcommands("/schedule")
        .iter()
        .map(|verb| verb.name)
        .collect();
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
    assert!(
        help.contains("/schedule"),
        "/schedule missing from /help: {help}"
    );
    // The verbs have to be discoverable: nobody guesses `log` from `list`.
    for verb in ["list", "add", "remove", "enable", "disable", "run", "log"] {
        assert!(
            help.contains(verb),
            "{verb} missing from the /schedule usage: {help}"
        );
    }
}
