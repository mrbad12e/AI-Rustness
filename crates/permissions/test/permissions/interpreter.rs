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
fn an_interpreter_grant_is_flagged_as_arbitrary_code() {
	// The policy only reads the command string, so `python3` stands for whatever
	// it execs. This is the case that made a denied `sed`/`ls` run anyway.
	assert!(Action::run_command("python3 -c 'print(1)'").invokes_interpreter());
	// Versioned interpreters are the same door; a virtualenv is just a path.
	assert!(Action::run_command("python3.12 x.py").invokes_interpreter());
	assert!(Action::run_command("/repo/myenv/bin/python x.py").invokes_interpreter());
	assert!(Action::run_command("~/myenv/bin/python").invokes_interpreter());
	assert!(Action::run_command("cargo test").invokes_interpreter());
	// The shell itself is the widest case, and the tool axis is the same door.
	assert!(Action::tool("bash").invokes_interpreter());

	// A single-purpose program is not a launcher, so the warning would be noise.
	assert!(!Action::run_command("mkdir -p x").invokes_interpreter());
	assert!(!Action::run_command("grep -n x file").invokes_interpreter());
	assert!(!Action::read_file("src/main.rs").invokes_interpreter());
	assert!(!Action::network("https://example.com").invokes_interpreter());
	assert!(!Action::tool("read_file").invokes_interpreter());
	// `git` is deliberately included: a pager, a hook, and `git -c core.pager=…`
	// all start another program.
	assert!(Action::run_command("git log").invokes_interpreter());

	let actions = vec![
		Action::run_command("mkdir"),
		Action::run_command("python3"),
	];
	let target = Action::run_command("mkdir x && python3 y.py");
	let request = ApprovalRequest {
		tool: "bash",
		actions: &actions,
		target: Some(&target),
	};
	let warning = request.warning().expect("an interpreter grant must warn");
	assert!(warning.contains("python3"), "{warning}");
	// The plain program in the same command must not be named as the culprit.
	assert!(!warning.contains("mkdir"), "{warning}");
}


#[test]
fn an_interpreter_warning_names_each_program_once() {
	// `Vec::dedup` only removes adjacent duplicates, so a command that mentions
	// the same interpreter twice used to print "python3, ls, python3".
	let actions = vec![
		Action::run_command("python3"),
		Action::run_command("cargo"),
		Action::run_command("python3"),
	];
	let target = Action::run_command("python3 a && cargo b && python3 c");
	let request = ApprovalRequest {
		tool: "bash",
		actions: &actions,
		target: Some(&target),
	};
	let warning = request.warning().expect("an interpreter grant must warn");
	assert_eq!(warning.matches("python3").count(), 1, "{warning}");
	assert_eq!(warning.matches("cargo").count(), 1, "{warning}");
}


