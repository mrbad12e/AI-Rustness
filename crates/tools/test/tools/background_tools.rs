use super::*;

/// The unified bash interface accepts OpenCode-style `background: true` and
/// creates the full-output log itself.
#[test]
fn bash_background_flag_starts_a_managed_logged_job() {
    let _guard = background_guard();
    clear_background_session("");
    let started = with_background_owner(None, || {
        execute_tool(
            "bash",
            &serde_json::json!({
                "command": "echo managed-output",
                "background": true,
            }),
        )
    })
    .expect("background bash should start");
    let id = id_from_started(&started);
    assert!(started.contains(".log"), "{started}");
    assert!(started.contains("background_poll"), "{started}");
    let report = poll_until_settled(&id);
    assert!(report.contains("exited 0"), "{report}");
    let log = report
        .lines()
        .find_map(|line| line.strip_prefix("log: "))
        .expect("poll includes managed log path");
    let written = fs::read_to_string(log).expect("managed log exists");
    assert!(written.contains("managed-output"), "{written}");
    clear_background_session("");
}

#[test]
fn bash_workdir_is_used_for_foreground_and_background_commands() {
    let _guard = background_guard();
    let workdir = temp_dir("bash-workdir");
    let workdir = workdir.to_str().expect("utf-8 path");
    let output = execute_tool(
        "bash",
        &serde_json::json!({
            "command": "pwd",
            "workdir": workdir,
        }),
    )
    .expect("foreground bash");
    assert!(output.contains(workdir), "{output}");

    clear_background_session("");
    let started = with_background_owner(None, || {
        execute_tool(
            "bash",
            &serde_json::json!({
                "command": "pwd",
                "workdir": workdir,
                "background": true,
            }),
        )
    })
    .expect("background bash");
    let report = poll_until_settled(&id_from_started(&started));
    assert!(report.contains(workdir), "{report}");
    clear_background_session("");
}

#[test]
fn completion_listener_is_notified_once_after_job_exit() {
    let _guard = background_guard();
    let (tx, rx) = std::sync::mpsc::channel();
    set_background_job_listener(Some(std::sync::Arc::new(move |message| {
        let _ = tx.send(message);
    })));
    clear_background_session("");
    let started = with_background_owner(None, || {
        execute_tool(
            "bash",
            &serde_json::json!({
                "command": "echo done",
                "background": true,
            }),
        )
    })
    .expect("background bash");
    let id = id_from_started(&started);
    let notification = rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("completion notification");
    assert!(notification.contains(&id), "{notification}");
    assert!(notification.contains("exited 0"), "{notification}");
    assert!(
        rx.try_recv().is_err(),
        "notification should be exactly once"
    );
    set_background_job_listener(None);
    clear_background_session("");
}

/// it. (The harness runs with at least one distinctive variable set.)
#[test]
fn background_exec_does_not_leak_the_harness_environment() {
    let _guard = background_guard();
    let dir = temp_dir("bg-env");
    let log = dir.join("env.log");
    let log = log.to_str().expect("utf-8 path");

    clear_background_session("");
    let secret = "HARNESS_TEST_SECRET";
    // SAFETY-adjacent: setting a variable only this test reads.
    unsafe { std::env::set_var(secret, "hunter2") };
    let started = with_background_owner(None, || {
        execute_tool(
            "background_exec",
            &serde_json::json!({
                "command": format!(
                    "if [ -n \"${{{secret}:-}}\" ]; then echo LEAKED >> {log}; else echo clean >> {log}; fi"
                ),
                "log": log,
            }),
        )
    });
    let started = match started {
        Ok(text) => text,
        Err(error) => {
            // An unsandboxed platform (no bwrap) refuses rather than widening.
            unsafe { std::env::remove_var(secret) };
            panic!("background_exec refused to start: {error}");
        }
    };
    poll_until_settled(&id_from_started(&started));
    let written = fs::read_to_string(&log).expect("env log written by the job");
    unsafe { std::env::remove_var(secret) };
    assert!(written.contains("clean"), "the job saw {written}");
    assert!(
        !written.contains("LEAKED"),
        "the job inherited a harness variable"
    );
    clear_background_session("");
}

/// `background_kill` stops a running job and says so, instead of leaving it to
/// burn until the 45 minute limit.
#[test]
fn background_kill_stops_a_running_job() {
    let _guard = background_guard();
    let dir = temp_dir("bg-kill");
    let log = dir.join("kill.log");
    let log = log.to_str().expect("utf-8 path");

    clear_background_session("");
    let started = with_background_owner(None, || {
        execute_tool(
            "background_exec",
            &serde_json::json!({ "command": "sleep 60", "log": log }),
        )
    })
    .expect("start");
    let id = id_from_started(&started);

    let report = execute_tool("background_kill", &serde_json::json!({ "id": id }))
        .expect("background_kill should succeed");
    assert!(report.contains("killed"), "{report}");

    // A second poll must not report it as running again.
    let after = execute_tool("background_poll", &serde_json::json!({ "id": id })).expect("poll");
    assert!(after.contains("killed"), "{after}");
    clear_background_session("");
}

/// The log argument is required and must name a `.log`/`.txt` file: a poll only
/// reports a bounded tail, so the full output has to live somewhere durable.
#[test]
fn background_exec_requires_a_log_path() {
    let _guard = background_guard();
    assert!(
        execute_tool(
            "background_exec",
            &serde_json::json!({ "command": "echo hi" })
        )
        .is_err()
    );
    let wrong = execute_tool(
        "background_exec",
        &serde_json::json!({ "command": "echo hi", "log": "/tmp/x.out" }),
    )
    .expect_err("a non-log extension is refused");
    assert!(wrong.contains(".log"), "{wrong}");
    assert!(
        wrong.contains("background_exec"),
        "the error names the tool: {wrong}"
    );
}

/// A directory granted for one turn only cannot back a background job: bwrap
/// fixes its mounts at `exec`, so the job would keep the grant long after the
/// user's "this turn only" answer expired.
#[test]
fn background_exec_refuses_a_turn_scoped_grant() {
    let _guard = background_guard();
    let dir = temp_dir("bg-grant");
    let outside = "/var/tmp/harness-bg-grant";
    let _ = fs::create_dir_all(outside);
    let grant = permissions::AccessGrant::write(outside);

    // Installed for the turn, but not in the persistent set.
    sandbox::set_access_grants(vec![grant.clone()]);
    sandbox::set_persistent_grants(Vec::new());
    let refused = with_background_owner(None, || {
        execute_tool(
            "background_exec",
            &serde_json::json!({
                "command": "echo hi",
                "log": dir.join("g.log").to_str().unwrap(),
            }),
        )
    })
    .expect_err("a one-turn grant must not back a background job");
    assert!(refused.contains(outside), "{refused}");
    assert!(
        refused.contains("session or project access"),
        "it must name the fix: {refused}"
    );

    // The same grant is fine once it is persistent (session or project access).
    sandbox::set_persistent_grants(vec![grant]);
    let dir_log = dir.join("ok.log");
    let started = with_background_owner(None, || {
        execute_tool(
            "background_exec",
            &serde_json::json!({
                "command": "echo ok",
                "log": dir_log.to_str().unwrap(),
            }),
        )
    })
    .expect("a persistent grant may back a job");
    poll_until_settled(&id_from_started(&started));
    sandbox::set_access_grants(Vec::new());
    sandbox::set_persistent_grants(Vec::new());
    let _ = fs::remove_dir_all(outside);
    clear_background_session("");
}

/// Jobs are scoped by session: one session's id is not addressable from another,
/// which is what makes `clear_session` (TUI `/new`, session switch) safe.
#[test]
fn background_jobs_are_session_scoped() {
    let _guard = background_guard();
    let dir = temp_dir("bg-scope");
    let log = dir.join("scope.log");
    let log = log.to_str().expect("utf-8 path");

    clear_background_session("session-a");
    clear_background_session("session-b");
    let started = with_background_owner(Some("session-a"), || {
        execute_tool(
            "background_exec",
            &serde_json::json!({ "command": "sleep 60", "log": log }),
        )
    })
    .expect("start");
    let id = id_from_started(&started);

    // The other session cannot see or kill it.
    let other = with_background_owner(Some("session-b"), || {
        execute_tool("background_poll", &serde_json::json!({ "id": id }))
    })
    .expect_err("another session must not address this job");
    assert!(other.contains("no job"), "{other}");
    assert!(
        with_background_owner(Some("session-b"), || execute_tool(
            "background_kill",
            &serde_json::json!({ "id": id })
        ))
        .is_err()
    );

    // The owner can, and clearing one session leaves the other's jobs alone.
    clear_background_session("session-b");
    assert_eq!(background_session_ids("session-a"), vec![id.clone()]);
    clear_background_session("session-a");
    assert!(background_session_ids("session-a").is_empty());
}

/// The `bash` timeout error reports both streams and names the recovery. It used
/// to discard stdout entirely and give the model nothing to act on.
#[test]
fn bash_timeout_reports_stdout_and_the_recovery() {
    let command = SandboxedCommand::new(
        "bash",
        &["-c", "echo out-line; echo err-line >&2; sleep 30"],
    )
    .expect("build command");
    let error = command
        .with_timeout(std::time::Duration::from_millis(400))
        .run_output()
        .expect_err("the command must be killed");
    let message = error.to_string();
    assert!(message.contains("timed out"), "{message}");
    assert!(
        message.contains("out-line"),
        "stdout was dropped: {message}"
    );
    assert!(message.contains("err-line"), "{message}");
    assert!(message.contains("background_exec"), "{message}");
}

/// `background_exec` is checked on the command axis exactly like `bash`, so a
/// deny-listed program cannot be reached by making the call non-blocking.
#[test]
fn background_exec_is_inspected_as_a_command_by_the_shell_policy() {
    // Both tools must yield a command target; the policy inspects that string.
    for tool in ["bash", "background_exec"] {
        assert!(
            background::checked_as_command(tool, "sed -i s/a/b/ x"),
            "{tool}"
        );
    }
}

/// The feature has to be reachable: three specs registered, the ids wired into
/// `bash`'s description, and the family kept away from sub-agents.
#[test]
fn background_tools_are_registered_and_leader_only() {
    for name in ["background_exec", "background_poll", "background_kill"] {
        let spec = tools()
            .iter()
            .find(|spec| spec.name == name)
            .unwrap_or_else(|| panic!("{name} must be registered"));
        // The description is where the model learns the log, the poll cadence and
        // the limit, so a silent schema would make the feature unusable.
        assert!(
            spec.description.contains("background"),
            "{name}: {}",
            spec.description
        );
        assert!(
            SubagentScope::Repo.keeps(&name),
            "{name} belongs to the repo lane"
        );
        assert!(
            !SubagentScope::Web.keeps(&name),
            "{name} must not be in the web lane"
        );
        assert!(
            SUBAGENT_EXCLUDED_TOOLS.contains(&name),
            "{name} is leader-only"
        );
        assert!(
            !subagent_tools(&[name]).contains(&name),
            "{name} leaked to a child"
        );
    }
    let exec = tools()
        .iter()
        .find(|spec| spec.name == "background_exec")
        .expect("registered");
    let required = exec.parameters["required"]
        .as_array()
        .expect("required list")
        .iter()
        .filter_map(|value| value.as_str())
        .collect::<Vec<_>>();
    assert!(required.contains(&"command"), "{required:?}");
    assert!(required.contains(&"log"), "{required:?}");
    // The 45 minute limit and the log are stated in the description, not only in
    // the result, because a model decides whether to use the tool from this text.
    assert!(
        exec.description.contains("45 minutes"),
        "{}",
        exec.description
    );
    assert!(exec.description.contains(".log"), "{}", exec.description);
}

/// Escalation is the one path that moves a command without anybody pressing a
/// key, so its rule has to be exact: a default call is waited for in full, and
/// only an explicit long `timeout_secs` hands off on its own.
#[test]
fn only_an_explicitly_long_timeout_escalates_by_itself() {
    // No `timeout_secs`: the default 300 s call is what the model asked for, and
    // escalating it would quietly turn every ordinary command into a job.
    assert_eq!(escalation(None), None);
    // At or under the window there is nothing to escape from: the call is short
    // enough that waiting is the whole point of asking for it.
    assert_eq!(escalation(Some(1)), None);
    assert_eq!(escalation(Some(120)), None);
    // Past it, the call has announced it is slow.
    assert_eq!(escalation(Some(121)), Some(ESCALATE_AFTER));
    assert_eq!(escalation(Some(900)), Some(ESCALATE_AFTER));
    // A nonsense value is not a reason to escalate: it is clamped, not obeyed.
    assert_eq!(escalation(Some(0)), None);
    // A huge one is clamped to the hour `command_timeout` allows, which is still
    // past the window.
    assert_eq!(escalation(Some(99_999)), Some(ESCALATE_AFTER));
}

/// `Ctrl-B` is a keystroke, and a keystroke can arrive when there is nothing to
/// aim at. Returning `false` is not enough: nothing may be recorded, or a `bash`
/// call that has not started yet is adopted before it runs a line while the user
/// is told nothing was running.
///
/// This is the bug the front ends' own guard hid: they only call
/// `request_hand_off` while `App::busy`, which is still true while a model request
/// is streaming — a far longer window than a `bash` call. And the *shape* of the
/// fix matters: a bare "set it true" cannot tell which call a request was for, and
/// the wrapped call's in-flight count outlives the hand-off by the instant it takes
/// to report, so that instant is enough to move the next command. A request
/// therefore names the wait it aims at.
#[test]
fn a_hand_off_request_with_nothing_running_does_not_poison_the_next_call() {
    let _guard = background_guard();
    assert!(
        !request_hand_off(),
        "there is no command in flight, so the request must be refused"
    );
    assert!(
        !hand_off_pending(),
        "a refused request must not be left pending for the next command"
    );

    // The proof that it is clear rather than merely unread: the next bounded call
    // runs to completion and answers, instead of being adopted on its first poll.
    let dir = temp_dir("bg-stale-request");
    let marker = dir.join("ran.txt");
    let command =
        sandbox::SandboxedCommand::new("sh", &["-c", &format!("echo ran > {0}", marker.display())])
            .expect("a sandboxed shell")
            .with_timeout(std::time::Duration::from_secs(30));
    let mut command = command;
    let ended = command
        .run_or_hand_off(
            std::time::Instant::now() + std::time::Duration::from_secs(30),
            || hand_off_pending(),
        )
        .expect("the command should run");
    assert!(
        matches!(ended, sandbox::Ended::Finished(_)),
        "a stale request handed off a call that had done nothing"
    );
    assert!(
        marker.exists(),
        "the command never ran, so this proves nothing"
    );
}

/// A pool of adopted jobs must actually keep running: the hand-off message tells
/// the model the command is STILL RUNNING and not to re-run it, so a job that dies
/// quietly is worse than a timeout, which at least reports itself.
///
/// Long enough to catch a job killed at the turn boundary: the previous code path
/// dropped the child with the tool call, and this command outlives the call by
/// several seconds.
#[test]
fn a_handed_off_command_keeps_running_after_the_waiting_call_returns() {
    let _guard = background_guard();
    if !sandbox_available() {
        return;
    }
    clear_background_session("");
    let dir = temp_dir("bg-keeps-running");
    let marker = dir.join("late.txt");
    let report = crate::background::run_bash_in(
        &format!("sleep 4; echo late > {0}", marker.display()),
        std::time::Instant::now() + std::time::Duration::from_secs(60),
        Some(std::time::Duration::from_millis(300)),
        "",
    );
    assert!(report.contains("STILL RUNNING"), "{report}");
    let id = report
        .split_whitespace()
        .find(|word| word.starts_with("bg"))
        .unwrap_or_else(|| panic!("no id in {report:?}"))
        .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_string();
    // The waiting call has returned by now. The command has not finished, so this
    // marker must not exist yet — and must exist afterwards.
    for _ in 0..100 {
        if marker.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        marker.exists(),
        "the handed-off command was killed instead of being kept: {report}"
    );
    let report =
        execute_tool("background_poll", &serde_json::json!({"id": id})).expect("background_poll");
    assert!(report.contains("exited 0"), "{report}");
    clear_background_session("");
}

/// A request must move *its* command and no other. Aiming by "is anything
/// running" instead of by identity is what let a `Ctrl-B` at the end of one turn
/// silently background the first command of the next.
#[test]
fn a_request_aimed_at_one_wait_does_not_move_a_later_one() {
    let _guard = background_guard();
    if !sandbox_available() {
        return;
    }
    let dir = temp_dir("bg-request-aim");
    let marker = dir.join("ran.txt");
    clear_background_session("");

    // The first call really runs, on another thread, because the asking happens in
    // the middle of it — the situation a keystroke arrives in.
    let first = std::thread::spawn(|| {
        crate::background::run_bash_in(
            "sleep 5",
            std::time::Instant::now() + std::time::Duration::from_secs(60),
            None,
            "",
        )
    });
    // Long enough for the wait to have begun: the request is only deliverable
    // while `InFlight` is held, which is the whole point of the count.
    std::thread::sleep(std::time::Duration::from_millis(300));
    let accepted = request_hand_off();
    let first_report = first.join().expect("the first call");
    assert!(
        first_report.contains("STILL RUNNING"),
        "the request did not move the wait it was aimed at (accepted={accepted}): {first_report}"
    );

    // Whatever the first call left behind — its own in-flight count is dropped only
    // after it has reported — the next one must run to completion.
    let second = crate::background::run_bash_in(
        &format!("echo ran > {0}", marker.display()),
        std::time::Instant::now() + std::time::Duration::from_secs(60),
        None,
        "",
    );
    assert!(
        !second.contains("STILL RUNNING"),
        "a spent request moved the next command: {second}"
    );
    assert!(marker.exists(), "the second command did not run: {second}");
    clear_background_session("");
}

/// The replay exists so the two minutes a build spent failing are not lost when
/// the user walks away from it. Both halves of the report have to say what they
/// actually cover: the replay is a snapshot taken at the hand-off, while
/// everything since — including output written before the first poll — is in the
/// other section, because the reader threads kept appending to the same buffers.
#[test]
fn the_hand_off_report_names_the_job_the_log_and_both_output_windows() {
    let requested = crate::background::hand_off_message("bg7", "/tmp/example.log", true);
    assert!(requested.contains("bg7"), "{requested}");
    assert!(requested.contains("STILL RUNNING"), "{requested}");
    // The three things a model needs or it will re-run the command.
    assert!(requested.contains("do not run it again"), "{requested}");
    assert!(requested.contains("/tmp/example.log"), "{requested}");
    assert!(requested.contains("background_poll"), "{requested}");
    assert!(requested.contains("before hand-off"), "{requested}");
    assert!(requested.contains("read_file"), "{requested}");
}

/// An adopted job tells the model where the full output is, so that file has to
/// exist and keep growing — the command never opened it, the harness does.
#[test]
fn an_adopted_command_writes_the_log_its_report_names() {
    let _guard = background_guard();
    if sandbox::availability().is_err() {
        return;
    }
    // A command that prints, keeps printing, and takes long enough to be adopted
    // on a deadline rather than finishing first.
    let command = "for i in 1 2 3 4 5 6 7 8; do echo line-$i; sleep 0.25; done";

    clear_background_session("");
    let report = crate::background::run_bash_in(
        command,
        std::time::Instant::now() + std::time::Duration::from_secs(60),
        Some(std::time::Duration::from_millis(600)),
        "",
    );
    assert!(report.contains("STILL RUNNING"), "{report}");
    let id = report
        .split_whitespace()
        .find(|word| word.starts_with("bg"))
        .unwrap_or_else(|| panic!("no id in {report:?}"))
        .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_string();
    let named = report
        .lines()
        .find(|line| line.contains(&id) && line.contains(".log"))
        .and_then(|line| {
            line.split_whitespace()
                .find(|word| word.ends_with(".log"))
                .map(str::to_string)
        })
        .expect("the report names the log path");
    assert!(named.contains(&id), "{named}");

    // Let the job finish, collecting every poll. The pre-hand-off output has two
    // legitimate homes and both must be checked: the report, when the replay buffer
    // was still there when the model polled, or the log, when the archive thread had
    // already drained it. Either way it is never lost — which is the whole point of
    // the replay.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut polls = String::new();
    loop {
        let report = execute_tool("background_poll", &serde_json::json!({"id": id}))
            .expect("background_poll");
        let settled = report.contains("exited") || report.contains("killed");
        polls.push_str(&report);
        if settled || std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        polls.contains("line-1"),
        "the output never reached a poll: {polls}"
    );

    // And the log the report names must be a real file holding both ends of the
    // output, since that is the handle it gives the model for the full run.
    let written = fs::read_to_string(&named).unwrap_or_default();
    assert!(
        written.contains("line-1") && written.contains("line-8"),
        "the log the report names says {written:?}"
    );
    clear_background_session("");
}
