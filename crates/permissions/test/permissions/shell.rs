use super::*;

#[test]
fn default_shell_policy_denies_builtin_replacements() {
    let policy = Policy::new().with_rules(default_session_rules("/repo"));

    let sed = policy.allows_bash("sed -n '1,20p' src/main.rs").unwrap();
    assert_eq!(sed.verdict, Verdict::Denied);
    assert!(sed.asks.is_empty());

    let pipeline = policy.allows_bash("cat Cargo.toml | grep name").unwrap();
    assert_eq!(pipeline.verdict, Verdict::Denied);

    // Builds and package managers are available without approval for dependency installs.
    let build = policy.allows_bash("cd crates/tools && cargo test").unwrap();
    assert_eq!(build.verdict, Verdict::Allowed);

    let curl = policy.allows_bash("curl https://example.com").unwrap();
    assert_eq!(curl.verdict, Verdict::Ask);
    assert_eq!(curl.asks, vec![Action::run_command("curl")]);

    let python = policy.allows_bash("python3 -c 'print(1)'").unwrap();
    assert_eq!(python.verdict, Verdict::Ask);
    assert_eq!(python.asks, vec![Action::run_command("python3")]);

    let rustc = policy.allows_bash("rustc --version").unwrap();
    assert_eq!(rustc.verdict, Verdict::Ask);

    // Basic shell tooling is still allowed without a prompt.
    let echo = policy.allows_bash("echo hi").unwrap();
    assert_eq!(echo.verdict, Verdict::Allowed);

    // Version control is no longer in the basic profile: `git` can write to the
    // working tree and to history, so it asks like a language runtime.
    let git = policy.allows_bash("git status --short").unwrap();
    assert_eq!(git.verdict, Verdict::Ask);
    assert_eq!(git.asks, vec![Action::run_command("git")]);

    // A program with no rule asks and reports what to grant.
    let unknown = policy.allows_bash("rm -rf target").unwrap();
    assert_eq!(unknown.verdict, Verdict::Ask);
    assert_eq!(unknown.asks, vec![Action::run_command("rm")]);

    // `sh -c` is parsed so the inner program is still checked.
    let inner = policy.allows_bash("sh -c 'sed -i s/a/b/ x'").unwrap();
    assert_eq!(inner.verdict, Verdict::Denied);
}

#[test]
fn a_denied_bash_call_reports_which_program_was_denied() {
    // The verdict alone cannot tell `bash ls` from a session with no `bash` tool
    // at all, and the refusal message used to guess wrong. Naming the program is
    // what lets the model switch program instead of abandoning the shell.
    let policy = Policy::new().with_rules(default_session_rules("/repo"));

    let ls = policy.allows_bash("ls -la").unwrap();
    assert_eq!(ls.verdict, Verdict::Denied);
    assert_eq!(ls.denied, vec!["ls".to_string()]);

    // Every denied program is reported, in command order, and only once.
    let both = policy
        .allows_bash("cd /tmp && ls && cat Cargo.toml")
        .unwrap();
    assert_eq!(both.verdict, Verdict::Denied);
    assert_eq!(both.denied, vec!["ls".to_string(), "cat".to_string()]);

    // A command with no denied program reports nothing, and package managers are
    // allowed for dependency installs.
    let ok = policy
        .allows_bash("cd crates/tools && cargo build")
        .unwrap();
    assert_eq!(ok.verdict, Verdict::Allowed);
    assert!(ok.denied.is_empty(), "{:?}", ok.denied);

    // A program that merely asks is not denied, so it must not be named either.
    let ask = policy.allows_bash("rm -rf target").unwrap();
    assert_eq!(ask.verdict, Verdict::Ask);
    assert!(ask.denied.is_empty(), "{:?}", ask.denied);
}

#[test]
fn default_session_rules_allow_absolute_paths_inside_the_project_and_tmp() {
    let policy = Policy::new().with_rules(default_session_rules("/work/repo"));

    for target in [
        "/work/repo",
        "/work/repo/src/main.rs",
        "/tmp/scratch.txt",
        "/tmp/build/out",
    ] {
        assert_eq!(
            policy.allows(&Action::read_file(target)).unwrap(),
            Verdict::Allowed,
            "expected read of {target} to be allowed"
        );
    }
    assert_eq!(
        policy
            .allows(&Action::write_file("/work/repo/src/main.rs"))
            .unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy
            .allows(&Action::write_file("/tmp/scratch.txt"))
            .unwrap(),
        Verdict::Allowed
    );

    // A scoped allow must not become a traversal or reach outside both roots.
    for target in [
        "/etc/passwd",
        "/work/repo/../secret",
        "/work/repo/../../etc/passwd",
        "/tmp/../etc/passwd",
    ] {
        assert_eq!(
            policy.allows(&Action::read_file(target)).unwrap(),
            Verdict::Denied,
            "expected read of {target} to be denied"
        );
    }
}

#[test]
fn an_allowed_pipeline_is_not_vetoed_by_its_downstream_filter() {
    let policy = Policy::new().with_rules(default_session_rules("/repo"));

    // The producer is allowed; the filter only trims its output. Before this,
    // one denied `tail`/`head`/`grep` turned the whole line into a denial. The
    // producer has to be allowed outright, so the lines use `echo`/`uname`/`df`
    // rather than a program that only asks (`git`, `cargo`).
    for command in [
        "echo diff 2>&1 | tail -5",
        "echo diff -- src/main.rs | head -50",
        "uname -a 2>&1 | grep -c Linux",
        "df -h | head -c 100",
        "cd crates/tools && df -h | tail -20",
    ] {
        assert_eq!(
            policy.allows_bash(command).unwrap().verdict,
            Verdict::Allowed,
            "{command}"
        );
    }

    // A producer that only *asks* leaves the filter unskipped, so the verdict stays
    // whatever the programs add up to: `git` asks and the filter does not rescue it
    // into an allow. This is what `git diff | tail -5` does now that version
    // control left the basic profile.
    for command in ["git diff 2>&1 | tail -5"] {
        assert_eq!(
            policy.allows_bash(command).unwrap().verdict,
            Verdict::Ask,
            "{command}"
        );
    }

    // A filter used as the reader is still a shell replacement, and a denied
    // producer is not rescued by piping it into an allowed filter.
    for command in [
        "grep -n permission src/main.rs",
        "cat Cargo.toml | grep name",
        "ls | head",
    ] {
        assert_eq!(
            policy.allows_bash(command).unwrap().verdict,
            Verdict::Denied,
            "{command}"
        );
    }

    // The bounded filters are ordinary pipeline tools now, not prompts.
    for command in [
        "head -5 src/main.rs",
        "wc -l src/main.rs",
        "sort Cargo.toml",
    ] {
        assert_eq!(
            policy.allows_bash(command).unwrap().verdict,
            Verdict::Allowed,
            "{command}"
        );
    }
}

#[test]
fn a_heredoc_body_is_not_parsed_as_programs() {
    let policy = Policy::new().with_rules(default_session_rules("/repo"));

    // The script starts lines with `tail` and `head`, which used to be read as
    // programs and veto the whole `python3 - <<'PY'` command. `python3` is not in
    // the basic profile any more, so the verdict is Ask — but the body must still
    // contribute no programs, or the ask would name `tail`/`head` instead.
    let script = "python3 - <<'PY'\ntail = \"\"\"\nhead = 1\nPY\n";
    assert_eq!(policy.allows_bash(script).unwrap().verdict, Verdict::Ask);
    assert_eq!(parse_programs(script), vec!["python3"]);

    // The line that opens the heredoc is still checked.
    let denied = "cat <<'EOF' > x\nhello\nEOF\n";
    assert_eq!(policy.allows_bash(denied).unwrap().verdict, Verdict::Denied);
}

#[test]
fn parse_programs_handles_pipelines_wrappers_and_shell_c() {
    assert_eq!(parse_programs("cargo test"), vec!["cargo"]);
    assert_eq!(parse_programs("cd x && cargo build"), vec!["cd", "cargo"]);
    assert_eq!(
        parse_programs("cat a | grep b | wc -l"),
        vec!["cat", "grep", "wc"]
    );
    assert_eq!(
        parse_programs("sudo env FOO=1 python3 script.py"),
        vec!["python3"]
    );
    assert_eq!(parse_programs("xargs -n 1 sed -i"), vec!["sed"]);
    assert_eq!(
        parse_programs("sh -c 'cargo test && sed -n 1p x'"),
        vec!["sh", "cargo", "sed"]
    );
    assert_eq!(
        parse_programs("echo 'sed is not a program here'"),
        vec!["echo"]
    );
}

#[test]
fn parse_programs_skips_shell_keywords_and_redirect_targets() {
    // Keywords are syntax, not programs. `for` and `done` used to contribute
    // their own asks, so one loop raised three separate permission questions.
    assert_eq!(
        parse_programs("for i in 1 2 3; do echo $i; done"),
        vec!["echo"]
    );
    assert_eq!(
        parse_programs("if true; then echo ok; else echo no; fi"),
        vec!["true", "echo", "echo"]
    );
    assert_eq!(
        parse_programs("while test -f x; do sleep 1; done"),
        vec!["test", "sleep"]
    );
    assert_eq!(parse_programs("! grep x y"), vec!["grep"]);

    // The `1` in `2>&1` is a redirect target split off by `&`.
    assert_eq!(
        parse_programs("nohup sleep 8 >/tmp/x 2>&1 &"),
        vec!["sleep"]
    );
}

#[test]
fn parse_programs_preserves_executable_paths_for_project_runtimes() {
    assert_eq!(
        parse_programs("cd /work/project && .venv/bin/python -c 'print(1)'"),
        vec!["cd", ".venv/bin/python"]
    );

    let policy = Policy::new()
        .with_rule(Rule::allow_command("cd"))
        .with_rule(Rule::allow_command(".venv/bin/python"))
        .with_rule(Rule::ask_command("*"));
    let allowed = policy
        .allows_bash("cd /work/project && .venv/bin/python -c 'print(1)'")
        .unwrap();
    assert_eq!(allowed.verdict, Verdict::Allowed);
    assert!(allowed.asks.is_empty());

    // The project-local approval must not silently approve a different runtime
    // with the same basename.
    let system = policy
        .allows_bash("cd /work/project && python -c 'print(1)'")
        .unwrap();
    assert_eq!(system.verdict, Verdict::Ask);
    assert_eq!(system.asks, vec![Action::run_command("python")]);

    let denied_system = Policy::new()
        .with_rule(Rule::allow_command(".venv/bin/python"))
        .with_rule(Rule::deny_command("python3"))
        .with_rule(Rule::ask_command("*"))
        .allows_bash(".venv/bin/python -c 'print(1)' && python3 -c 'print(2)'")
        .unwrap();
    assert_eq!(denied_system.verdict, Verdict::Denied);
    assert_eq!(denied_system.denied, vec!["python3"]);
}
