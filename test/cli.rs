use super::parse_from;

fn parse(args: &[&str]) -> Result<super::Cli, String> {
    parse_from(args.iter().map(|arg| (*arg).to_string()))
}

#[test]
fn parses_flag_aliases_and_values() {
    for flag in ["-r", "--resume"] {
        assert_eq!(
            parse(&[flag, "latest"]).unwrap().resume.as_deref(),
            Some("latest")
        );
    }
    for flag in ["-l", "--list"] {
        assert!(parse(&[flag]).unwrap().list);
    }
    for flag in ["-c", "--continue"] {
        assert!(parse(&[flag]).unwrap().continue_session);
    }
    let cli = parse(&["--db=/tmp/test.db", "--provider=saved", "--prompt=hello"]).unwrap();
    assert_eq!(cli.db.unwrap(), std::path::PathBuf::from("/tmp/test.db"));
    assert_eq!(cli.provider.as_deref(), Some("saved"));
    assert_eq!(cli.prompt.as_deref(), Some("hello"));
    let cli = parse(&["--web", "--web-port=9000", "--web-allow-remote"]).unwrap();
    assert_eq!(cli.web_port, Some(9000));
    assert!(cli.web_allow_remote);
}

#[test]
fn missing_values_and_invalid_arguments_keep_their_errors() {
    for (args, expected) in [
        (vec!["--db"], "--db requires a path"),
        (
            vec!["--rename", "id"],
            "--rename requires an id and a title",
        ),
        (
            vec!["--web", "--web-port", "bad"],
            "--web-port must be a number",
        ),
        (
            vec!["--schedule-every", "bad"],
            "--schedule-every must be a number of minutes",
        ),
        (vec!["--provider="], "--provider must not be empty"),
        (vec!["--prompt", "  "], "--prompt must not be empty"),
        (vec!["--unknown"], "unknown argument: --unknown"),
    ] {
        assert_eq!(parse(&args).err().as_deref(), Some(expected), "{args:?}");
    }
}

#[test]
fn conflicts_keep_their_validation_order_and_errors() {
    for (args, expected) in [
        (
            vec!["--resume", "latest", "--continue"],
            "--resume and --continue both name the session to open",
        ),
        (
            vec!["--list", "--web"],
            "choose only one of --list, --resume/--continue, --rename, --delete, --web",
        ),
        (
            vec!["--web-port=9000"],
            "--web-port and --web-allow-remote require --web",
        ),
        (
            vec!["--continue", "--choose"],
            "--provider and --choose only apply to new sessions, not --resume/--continue",
        ),
        (
            vec!["--list", "--prompt=hello"],
            "--prompt cannot be combined with --list, --rename, --delete, or --web",
        ),
    ] {
        assert_eq!(parse(&args).err().as_deref(), Some(expected), "{args:?}");
    }
}

#[test]
fn effort_and_thinking_preserve_argument_order() {
    let cli = parse(&["--no-thinking", "--effort", "high"]).unwrap();
    assert_eq!(cli.thinking, None);
    assert_eq!(cli.effort.as_deref(), Some("high"));
    let cli = parse(&["--effort", "high", "--no-thinking"]).unwrap();
    assert_eq!(cli.thinking, Some(false));
    assert!(parse(&["--effort", "invalid"]).is_err());
}

#[test]
fn schedule_flags_preserve_the_declared_policy_path() {
    let cli = parse(&[
        "--schedule-add",
        "nightly",
        "--schedule-mode",
        "apply",
        "--schedule-rules",
        "/tmp/rules.json",
        "--schedule-every",
        "30",
        "--schedule-task",
        "review",
    ])
    .unwrap();
    assert_eq!(cli.schedule_add.as_deref(), Some("nightly"));
    assert_eq!(cli.schedule_mode.as_deref(), Some("apply"));
    assert_eq!(
        cli.schedule_rules.unwrap(),
        std::path::PathBuf::from("/tmp/rules.json")
    );
    assert_eq!(cli.schedule_every, Some(30));
    assert_eq!(cli.schedule_task.as_deref(), Some("review"));
}
