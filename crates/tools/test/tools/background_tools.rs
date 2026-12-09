use super::*;

/// The whole point of the feature: a command that outlives its own tool call is
/// started, reported running, and later observed to have finished.
#[test]
fn background_exec_starts_a_job_that_outlives_the_call_and_is_polled_to_completion() {
	let _guard = background_guard();
	let dir = temp_dir("bg-basic");
	let log = dir.join("job.log");
	let log = log.to_str().expect("utf-8 path");

	clear_background_session("");
	let started = with_background_owner(None, || {
		execute_tool(
			"background_exec",
			&serde_json::json!({
				"command": format!("sleep 0.3; echo finished >> {log}"),
				"log": log,
			}),
		)
	})
	.expect("background_exec should start a job");
	// The result has to tell the model how long it may run and how to read it.
	let id = id_from_started(&started);
	assert!(id.starts_with("bg"), "{started}");
	assert!(started.contains(log), "{started}");
	assert!(started.contains("45 min"), "{started}");
	assert!(started.contains("background_poll"), "{started}");

	let report = poll_until_settled(&id);
	assert!(report.contains("exited 0"), "{report}");
	assert!(report.contains(log), "{report}");

	// The command really ran, which is what makes the log worth reading.
	let written = fs::read_to_string(&log).expect("log written by the job");
	assert!(written.contains("finished"), "{written}");
	clear_background_session("");
}


/// A job must not be a way around the sandbox's environment allowlist: the child
/// is spawned by `SandboxedCommand`, so the harness's own variables never reach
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
	assert!(!written.contains("LEAKED"), "the job inherited a harness variable");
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
	assert!(execute_tool(
		"background_exec",
		&serde_json::json!({ "command": "echo hi" })
	)
	.is_err());
	let wrong = execute_tool(
		"background_exec",
		&serde_json::json!({ "command": "echo hi", "log": "/tmp/x.out" }),
	)
	.expect_err("a non-log extension is refused");
	assert!(wrong.contains(".log"), "{wrong}");
	assert!(wrong.contains("background_exec"), "the error names the tool: {wrong}");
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
	assert!(refused.contains("request_access"), "it must name the fix: {refused}");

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
	assert!(with_background_owner(Some("session-b"), || execute_tool(
		"background_kill",
		&serde_json::json!({ "id": id })
	))
	.is_err());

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
	let command = SandboxedCommand::new("bash", &["-c", "echo out-line; echo err-line >&2; sleep 30"])
		.expect("build command");
	let error = command
		.with_timeout(std::time::Duration::from_millis(400))
		.run_output()
		.expect_err("the command must be killed");
	let message = error.to_string();
	assert!(message.contains("timed out"), "{message}");
	assert!(message.contains("out-line"), "stdout was dropped: {message}");
	assert!(message.contains("err-line"), "{message}");
	assert!(message.contains("background_exec"), "{message}");
}


/// `background_exec` is checked on the command axis exactly like `bash`, so a
/// deny-listed program cannot be reached by making the call non-blocking.
#[test]
fn background_exec_is_inspected_as_a_command_by_the_shell_policy() {
	// Both tools must yield a command target; the policy inspects that string.
	for tool in ["bash", "background_exec"] {
		assert!(background::checked_as_command(tool, "sed -i s/a/b/ x"), "{tool}");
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
		assert!(spec.description.contains("background"), "{name}: {}", spec.description);
		assert!(
			SubagentScope::Repo.keeps(&name),
			"{name} belongs to the repo lane"
		);
		assert!(
			!SubagentScope::Web.keeps(&name),
			"{name} must not be in the web lane"
		);
		assert!(SUBAGENT_EXCLUDED_TOOLS.contains(&name), "{name} is leader-only");
		assert!(!subagent_tools(&[name]).contains(&name), "{name} leaked to a child");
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
	assert!(exec.description.contains("45 minutes"), "{}", exec.description);
	assert!(exec.description.contains(".log"), "{}", exec.description);
}
