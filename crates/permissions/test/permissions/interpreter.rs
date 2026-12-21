use super::*;

#[test]
fn grant_summary_names_the_actions_a_session_allow_would_store() {
    let actions = vec![
        Action::run_command("mkdir"),
        Action::run_command("sleep"),
        Action::run_command("sleep"),
    ];
    let target = Action::run_command("mkdir -p /tmp/x; sleep 1");
    let request = ApprovalRequest {
        tool: "bash",
        actions: &actions,
        target: Some(&target),
    };

    assert_eq!(request.summary(), "command mkdir -p /tmp/x; sleep 1");
    // A session grant is per program, so the prompt must not pretend it covers
    // only the command line the user was shown.
    assert_eq!(request.grant_summary(), "command mkdir, command sleep");
    // Neither program can start another one, so there is nothing to warn about.
    assert_eq!(request.warning(), None);
}

#[test]
fn a_shell_grant_is_flagged_as_arbitrary_code() {
    // The policy only reads the command string, so a shell stands for whatever
    // its script execs. This is the case that made a denied `sed`/`ls` run anyway.
    assert!(Action::run_command("bash -c 'sed -i x y'").invokes_interpreter());
    assert!(Action::run_command("/bin/zsh -c 'ls'").invokes_interpreter());
    // The shell itself is the widest case, and the tool axis is the same door.
    assert!(Action::tool("bash").invokes_interpreter());

    // Every other program that execs sits behind `ask_command("*")` in the
    // default profile, so the prompt already asks about it and naming it here
    // would only repeat the prompt.
    assert!(!Action::run_command("python3 -c 'print(1)'").invokes_interpreter());
    assert!(!Action::run_command("cargo test").invokes_interpreter());
    assert!(!Action::run_command("git log").invokes_interpreter());
    assert!(!Action::run_command("mkdir -p x").invokes_interpreter());
    assert!(!Action::read_file("src/main.rs").invokes_interpreter());
    assert!(!Action::network("https://example.com").invokes_interpreter());
    assert!(!Action::tool("read_file").invokes_interpreter());

    let actions = vec![
        Action::run_command("mkdir"),
        Action::run_command("sh -c 'rm -rf /tmp/x'"),
    ];
    let target = Action::run_command("mkdir x && sh -c 'rm -rf /tmp/x'");
    let request = ApprovalRequest {
        tool: "bash",
        actions: &actions,
        target: Some(&target),
    };
    let warning = request.warning().expect("a shell grant must warn");
    assert!(warning.contains("sh"), "{warning}");
    // The plain program in the same command must not be named as the culprit.
    assert!(!warning.contains("mkdir"), "{warning}");
}

#[test]
fn the_command_program_is_the_first_word_without_its_directory() {
    assert_eq!(Action::run_command("cargo test").command_program(), "cargo");
    assert_eq!(
        Action::run_command("/repo/myenv/bin/python x.py").command_program(),
        "python"
    );
    assert_eq!(Action::run_command("").command_program(), "");
}

#[test]
fn a_shell_warning_names_each_program_once() {
    // `Vec::dedup` only removes adjacent duplicates, so a command that mentions
    // the same shell twice used to print "sh, ls, sh".
    let actions = vec![
        Action::run_command("sh"),
        Action::run_command("zsh"),
        Action::run_command("sh"),
    ];
    let target = Action::run_command("sh a && zsh b && sh c");
    let request = ApprovalRequest {
        tool: "bash",
        actions: &actions,
        target: Some(&target),
    };
    let warning = request.warning().expect("a shell grant must warn");
    assert_eq!(warning.matches("sh,").count(), 1, "{warning}");
    assert_eq!(warning.matches("zsh").count(), 1, "{warning}");
}
