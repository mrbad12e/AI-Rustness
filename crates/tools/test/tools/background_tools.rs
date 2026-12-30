use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn wait_for_exit(id: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let job = list_background_jobs_for("")
            .into_iter()
            .find(|row| row.id == id)
            .unwrap();
        if job.status != "running" {
            assert_eq!(job.status, "exited 0");
            return;
        }
        assert!(Instant::now() < deadline, "job {id} did not exit");
        std::thread::sleep(Duration::from_millis(25));
    }
}

// The log writer drains the pipes asynchronously, even after the shell exits.
fn wait_for_log(path: &str, expected: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = fs::read_to_string(path).expect("read job log");
        if text.contains(expected) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "missing {expected:?} in {text:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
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

    let job = hand_off_shell("", "sleep 0.3; pwd", workdir);
    wait_for_exit(&job.id);
    assert!(wait_for_log(&job.log, workdir).contains(workdir));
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
    let id = hand_off_shell("", "sleep 0.3; echo done", "").id;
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
/// The `bash` timeout error reports both streams and names the recovery. It used
/// to discard stdout entirely and give the model nothing to act on.
#[test]
fn bash_cancellation_kills_the_process_tree() {
    let _guard = background_guard();
    if !sandbox_available() {
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let command = SandboxedCommand::new("bash", &["-c", "sleep 30"])
        .expect("build command")
        .with_timeout(Duration::from_secs(30));
    let mut command = command;
    let cancel_for_wait = Arc::clone(&cancel);
    let trigger = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        cancel_for_wait.store(true, Ordering::SeqCst);
    });
    let ended = command
        .run_or_hand_off_with_cancel(
            Instant::now() + Duration::from_secs(30),
            || false,
            || cancel.load(Ordering::SeqCst),
        )
        .expect("cancelled command");
    trigger.join().expect("cancellation trigger");
    assert!(matches!(ended, sandbox::Ended::Cancelled(_)));
}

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
    assert!(message.contains("timeout_secs"), "{message}");
}

#[test]
fn agent_background_tools_are_absent_and_stale_calls_are_refused() {
    for name in ["background_exec", "background_poll", "background_kill"] {
        assert!(!tools().iter().any(|spec| spec.name == name));
        assert!(!subagent_tools(&[name]).contains(&name));
        let args = serde_json::json!({"command":"true", "log":"/tmp/disabled.log", "id":"bg1"});
        assert!(execute_tool(name, &args).unwrap_err().contains("disabled"));
    }
    for name in ["bash", "subagent"] {
        let spec = tools().iter().find(|spec| spec.name == name).unwrap();
        assert!(spec.parameters["properties"].get("background").is_none());
        assert!(spec.parameters["properties"].get("log").is_none());
    }
    for args in [
        serde_json::json!({"command":"true", "background":true}),
        serde_json::json!({"command":"true", "background":"true"}),
        serde_json::json!({"command":"true", "log":"/tmp/disabled.log"}),
    ] {
        assert!(
            execute_tool("bash", &args)
                .unwrap_err()
                .contains("disabled")
        );
    }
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
    wait_for_exit(&id);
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
    assert!(!requested.contains("background_poll"), "{requested}");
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
    wait_for_exit(&id);
    let written = wait_for_log(&named, "line-8");
    assert_eq!(
        written.lines().collect::<Vec<_>>(),
        [
            "line-1", "line-2", "line-3", "line-4", "line-5", "line-6", "line-7", "line-8",
        ]
    );

    clear_background_session("");
}
