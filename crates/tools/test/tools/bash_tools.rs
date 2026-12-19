use super::*;

#[test]
fn command_timeout_keeps_the_default_and_clamps_the_requested_value() {
    use std::time::Duration;
    assert_eq!(sandbox::command_timeout(None), Duration::from_secs(300));
    assert_eq!(
        sandbox::command_timeout(Some(900)),
        Duration::from_secs(900)
    );
    // Out-of-range input is clamped instead of rejected: 0 meant "run quickly",
    // and an enormous value must not stall the turn for hours.
    assert_eq!(sandbox::command_timeout(Some(0)), Duration::from_secs(1));
    assert_eq!(
        sandbox::command_timeout(Some(99_999)),
        Duration::from_secs(3_600)
    );
}

#[test]
fn bash_accepts_a_per_call_timeout() {
    let _guard = background_guard();
    if !sandbox_available() {
        return;
    }
    let result = execute_tool(
        "bash",
        &serde_json::json!({"command": "echo ok", "timeout_secs": 5}),
    )
    .expect("bash");
    assert_eq!(result.trim(), "ok");
}

#[test]
fn execute_tool_caps_a_large_bash_result() {
    let _guard = background_guard();
    if !sandbox_available() {
        return;
    }
    let result = execute_tool(
        "bash",
        &serde_json::json!({"command": "head -c 200000 /dev/zero | tr '\\0' x"}),
    )
    .expect("bash");
    assert!(result.contains("tool output truncated"), "{}", result);
    assert!(result.chars().count() < MAX_TOOL_OUTPUT_CHARS + 200);
}

#[test]
fn a_backgrounded_child_does_not_delay_the_result() {
    let _guard = background_guard();
    if !sandbox_available() {
        return;
    }
    // The shell exits immediately, but `sleep` inherits stdout and holds the
    // pipe open. `Command::output()` waited for that child (8s measured); the
    // runner must return as soon as the shell exits.
    let started = std::time::Instant::now();
    let output =
        sandbox::run_command("sh", &["-c", "sleep 5 & echo launched"]).expect("background child");
    assert_eq!(output.trim(), "launched");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "background child delayed the result: {:?}",
        started.elapsed()
    );
}

#[test]
fn a_hung_command_is_killed_at_the_timeout() {
    let _guard = grant_guard();
    if !sandbox_available() {
        return;
    }
    let mut command = sandbox::SandboxedCommand::new("sh", &["-c", "sleep 5"])
        .expect("sandboxed command")
        .with_timeout(std::time::Duration::from_millis(300));
    let started = std::time::Instant::now();
    let error = command.run().expect_err("must time out");
    assert!(error.to_string().contains("timed out"), "{error}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "timeout took {:?}",
        started.elapsed()
    );
}
