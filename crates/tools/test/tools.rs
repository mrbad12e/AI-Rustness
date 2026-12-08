//! Unit tests for the `tools` crate. These only touch files in temp dirs.

use std::env;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// A scratch directory that deletes itself when the test ends.
///
/// These tests used to leave one `my-rust-harness-tools-*` directory behind each,
/// so every run added to a pile in `/tmp` that nothing ever pruned.
struct Scratch(PathBuf);

impl Deref for Scratch {
	type Target = Path;

	fn deref(&self) -> &Path {
		&self.0
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		// Never panic while unwinding from a failing assertion.
		let _ = fs::remove_dir_all(&self.0);
	}
}

fn temp_dir(name: &str) -> Scratch {
	static NEXT: AtomicUsize = AtomicUsize::new(0);
	let dir = env::temp_dir().join(format!(
		"my-rust-harness-tools-{}-{}-{}",
		process::id(),
		name,
		NEXT.fetch_add(1, Ordering::Relaxed)
	));
	fs::create_dir_all(&dir).expect("create temp dir");
	Scratch(dir)
}

fn replace(path: &Path, old_str: &str, new_str: &str) -> Result<String, String> {
	str_replace(path.to_str().expect("utf-8 path"), old_str, new_str, false)
}

fn replace_all(path: &Path, old_str: &str, new_str: &str) -> Result<String, String> {
	str_replace(path.to_str().expect("utf-8 path"), old_str, new_str, true)
}

/// The grant registry is process-wide (like the real turn loop's), so tests that
/// install or clear grants must not overlap: one test's `set_access_grants(vec![])`
/// would otherwise pull a directory out from under another test's command.
fn grant_guard() -> std::sync::MutexGuard<'static, ()> {
	static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
	LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The decision store and its listener are process-wide too, and that is
/// sharper than the grant registry: while a listener is installed the session
/// counts as *interactive*, so a `decision_ask` in one test blocks waiting for a
/// human instead of failing open — a neighbouring test that expects the
/// fail-open line would sit there for the full 300 s timeout. The end-to-end
/// test installs a listener, so every decision test takes this lock.
fn decision_guard() -> std::sync::MutexGuard<'static, ()> {
	static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
	LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether the platform can sandbox a command at all.
///
/// `SandboxedCommand::new` now fails closed when `bwrap`/`sandbox-exec` is
/// missing, so a machine without the helper cannot exercise these tests. They
/// skip rather than fail, because "no sandbox installed" is an environment
/// fact, not a product regression.
fn sandbox_available() -> bool {
	sandbox::SandboxedCommand::new("true", &[] as &[&str]).is_ok()
}

#[test]
fn str_replace_reports_the_line_it_changed() {
	let dir = temp_dir("report");
	let path = dir.join("demo.rs");
	fs::write(&path, "fn main() {\n    let answer = 1;\n}\n").expect("write");

	let result = replace(&path, "let answer = 1;", "let answer = 42;").expect("replace");
	assert!(result.contains("at line 2"), "{}", result);
	assert!(result.contains("2:     let answer = 42;"), "{}", result);
	assert_eq!(
		fs::read_to_string(&path).expect("read"),
		"fn main() {\n    let answer = 42;\n}\n"
	);
}

#[test]
fn str_replace_refuses_a_snippet_that_cuts_a_token() {
	// Regression: replacing the prefix `let answer = 4` used to rewrite the
	// line to `let answer = 72;` and report success.
	let dir = temp_dir("torn");
	let path = dir.join("demo.rs");
	fs::write(&path, "let answer = 42;\n").expect("write");

	let error = replace(&path, "let answer = 4", "let answer = 7").expect_err("torn token");
	assert!(error.contains("ends inside a word or number"), "{}", error);
	assert!(error.contains("let answer = 42;"), "{}", error);
	assert_eq!(
		fs::read_to_string(&path).expect("read"),
		"let answer = 42;\n"
	);
}

#[test]
fn str_replace_refuses_a_snippet_that_starts_inside_a_token() {
	let dir = temp_dir("torn-start");
	let path = dir.join("demo.rs");
	fs::write(&path, "let max_value = 42;\n").expect("write");

	let error = replace(&path, "value = 42;", "value = 7;").expect_err("torn token");
	assert!(error.contains("starts inside a word or number"), "{}", error);
	assert!(error.contains("let max_value = 42;"), "{}", error);
	assert_eq!(
		fs::read_to_string(&path).expect("read"),
		"let max_value = 42;\n"
	);
}

#[test]
fn str_replace_lists_ambiguous_matches() {
	let dir = temp_dir("ambiguous");
	let path = dir.join("demo.rs");
	fs::write(&path, "a = 1;\nb = 2;\na = 1;\n").expect("write");

	let error = replace(&path, "a = 1;", "a = 3;").expect_err("ambiguous");
	assert!(error.contains("occurs 2 times"), "{}", error);
	assert!(error.contains("lines 1, 3"), "{}", error);
	assert_eq!(
		fs::read_to_string(&path).expect("read"),
		"a = 1;\nb = 2;\na = 1;\n"
	);
}

#[test]
fn str_replace_points_at_a_whitespace_mismatch() {
	// A tab-indented line does not contain a space-indented snippet, but the
	// trimmed text matches, so the miss can name the line.
	let dir = temp_dir("space");
	let path = dir.join("demo.rs");
	fs::write(&path, "fn main() {\n\tlet answer = 1;\n}\n").expect("write");

	let error = replace(&path, "    let answer = 1;", "    let answer = 2;").expect_err("indent");
	assert!(
		error.contains("line 2 matches apart from surrounding whitespace"),
		"{}",
		error
	);
	assert!(error.contains("let answer = 1;"), "{}", error);
	assert_eq!(
		fs::read_to_string(&path).expect("read"),
		"fn main() {\n\tlet answer = 1;\n}\n"
	);
}

#[test]
fn str_replace_explains_a_crlf_mismatch() {
	let dir = temp_dir("crlf");
	let path = dir.join("demo.rs");
	fs::write(&path, "a = 1;\r\nb = 2;\r\n").expect("write");

	let error = replace(&path, "a = 1;\nb = 2;", "c").expect_err("crlf");
	assert!(error.contains("CRLF"), "{}", error);
	assert_eq!(
		fs::read_to_string(&path).expect("read"),
		"a = 1;\r\nb = 2;\r\n"
	);
}

#[test]
fn str_replace_rejects_an_empty_old_str() {
	let dir = temp_dir("empty");
	let path = dir.join("demo.rs");
	fs::write(&path, "x\n").expect("write");

	let error = replace(&path, "", "y").expect_err("empty old_str");
	assert!(error.contains("old_str is empty"), "{}", error);
	assert_eq!(fs::read_to_string(&path).expect("read"), "x\n");
}

#[test]
fn str_replace_replace_all_rewrites_every_occurrence() {
	let dir = temp_dir("replace-all");
	let path = dir.join("demo.rs");
	fs::write(&path, "lines.iter();\nlines.len();\nlines.iter();\n").expect("write");

	let result = replace_all(&path, "lines.iter()", "lines.0.iter()").expect("replace all");
	assert!(result.contains("Replaced 2 occurrence(s)"), "{}", result);
	assert_eq!(
		fs::read_to_string(&path).expect("read"),
		"lines.0.iter();\nlines.len();\nlines.0.iter();\n"
	);
}

#[test]
fn str_replace_replace_all_still_refuses_a_torn_token() {
	let dir = temp_dir("replace-all-torn");
	let path = dir.join("demo.rs");
	fs::write(&path, "let answer = 42;\n").expect("write");

	let error = replace_all(&path, "let answer = 4", "x").expect_err("torn token");
	assert!(error.contains("ends inside a word or number"), "{}", error);
	assert_eq!(fs::read_to_string(&path).expect("read"), "let answer = 42;\n");
}

#[test]
fn str_replace_explains_a_snippet_that_skips_part_of_the_file() {
	// The model combined the `Entry` struct with the `impl` that follows the
	// separate `Tool` struct. The miss should name the gap, not just "not found".
	let dir = temp_dir("near-miss");
	let path = dir.join("demo.rs");
	fs::write(
		&path,
		"#[derive(Debug)]\npub struct Entry {\n    pub tool: Option<Tool>,\n}\n\n/// A tool request.\npub(crate) struct Tool {\n    pub name: String,\n}\n\nimpl Entry {\n    pub fn new() -> Self { Self }\n}\n",
	)
	.expect("write");

	let old_str = "#[derive(Debug)]\npub struct Entry {\n    pub tool: Option<Tool>,\n}\n\nimpl Entry {\n    pub fn new() -> Self { Self }\n}";
	let error = replace(&path, old_str, "x").expect_err("near miss");
	assert!(error.contains("first 5 lines match"), "{}", error);
	assert!(error.contains("old_str line 6"), "{}", error);
	assert!(error.contains("A tool request"), "{}", error);
}

#[test]
fn clip_tool_output_keeps_the_head_and_tail() {
	let text = format!(
		"{}MIDDLE{}",
		"h".repeat(MAX_TOOL_OUTPUT_CHARS),
		"t".repeat(MAX_TOOL_OUTPUT_CHARS)
	);
	let clipped = clip_tool_output(text);
	assert!(clipped.starts_with("hhhh"), "{}", clipped);
	assert!(clipped.ends_with("tttt"), "{}", clipped);
	assert!(!clipped.contains("MIDDLE"), "{}", clipped);
	assert!(clipped.contains("tool output truncated"), "{}", clipped);
	assert!(clipped.chars().count() < MAX_TOOL_OUTPUT_CHARS * 2);
}

#[test]
fn clip_tool_output_leaves_small_results_alone() {
	assert_eq!(clip_tool_output("short".to_string()), "short");
}

#[test]
fn read_file_returns_the_whole_file_when_it_fits() {
	let dir = temp_dir("read-file-whole");
	let path = dir.join("small.txt");
	let body: String = (1..=1_000).map(|n| format!("line {n}\n")).collect();
	fs::write(&path, &body).expect("write");

	let result = read_file(path.to_str().expect("utf-8 path")).expect("read");
	// Transparent pagination means no page at all for a file that fits: the
	// model gets every line, in order, with no footer to follow.
	assert_eq!(result, body);
	assert!(!result.contains("[read_file:"));
	assert!(!result.contains("tool output truncated"));
}

#[test]
fn read_file_preserves_crlf_line_endings() {
	let dir = temp_dir("read-file-crlf");
	let path = dir.join("windows.txt");
	// Line endings must survive the read: an LF-only rendering would make every
	// snippet the model copies from it unmatchable by `str_replace`.
	let body = "one\r\ntwo\r\n";
	fs::write(&path, body).expect("write");

	let result = read_file(path.to_str().expect("utf-8 path")).expect("read");
	assert_eq!(result, body);
}

#[test]
fn read_file_stops_at_the_read_budget_and_names_the_rest() {
	let dir = temp_dir("read-file-budget");
	let path = dir.join("long.txt");
	let body: String = (1..=8_000).map(|n| format!("line {n}\n")).collect();
	fs::write(&path, body).expect("write");

	let result = read_file(path.to_str().expect("utf-8 path")).expect("read");
	assert!(
		result.contains("has 8000 lines; showing lines 1-"),
		"{}",
		&result[result.len().saturating_sub(200)..]
	);
	assert!(result.contains("call read_lines with start="), "{}", result);
	// The whole point: stay under the global clip, which would drop the middle.
	assert!(result.chars().count() <= READ_MAX_CHARS + 500);
	assert!(!result.contains("tool output truncated"));
}

#[test]
fn read_file_returns_a_long_line_whole_when_it_fits() {
	let dir = temp_dir("read-file-long-line");
	let path = dir.join("min.js");
	// A 10 kB line is large but still fits one tool result, so it must not be
	// clipped just for being long.
	let line = "x".repeat(10_000);
	fs::write(&path, format!("{line}\ntail\n")).expect("write");

	let result = read_file(path.to_str().expect("utf-8 path")).expect("read");
	assert!(result.contains(&line), "long line was clipped");
	assert!(result.contains("tail"), "{}", result);
	assert!(!result.contains("[read_file:"), "{}", result);
}

#[test]
fn read_file_clips_a_line_larger_than_the_whole_budget() {
	let dir = temp_dir("read-file-huge-line");
	let path = dir.join("one-line.txt");
	let line = "z".repeat(READ_MAX_CHARS + 10_000);
	fs::write(&path, line).expect("write");

	let result = read_file(path.to_str().expect("utf-8 path")).expect("read");
	assert!(result.contains("(line 1 is clipped)"), "{}", result);
	assert!(result.contains("use grep to find offsets"), "{}", result);
	assert!(result.chars().count() <= READ_MAX_CHARS + 500);
}

#[test]
fn read_lines_reports_a_start_past_the_end() {
	let dir = temp_dir("read-lines-past-end");
	let path = dir.join("small.txt");
	fs::write(&path, "one\ntwo\nthree\n").expect("write");

	let result = read_lines(path.to_str().expect("utf-8 path"), 10, None).expect("read");
	// Clamping used to return the last line, which reads as a successful read of
	// the wrong part of the file.
	assert!(result.contains("past the end of the file (3 lines)"), "{}", result);
}

#[test]
fn read_lines_is_bounded_and_says_where_to_continue() {
	let dir = temp_dir("read-lines-budget");
	let path = dir.join("long.txt");
	let body: String = (1..=8_000).map(|n| format!("line {n}\n")).collect();
	fs::write(&path, body).expect("write");

	let result = read_lines(path.to_str().expect("utf-8 path"), 1, None).expect("read");
	assert!(result.contains("of 8000 lines"), "{}", result);
	assert!(result.contains("call again with start="), "{}", result);
	assert!(result.chars().count() <= READ_MAX_CHARS + 500);
}

#[test]
fn read_lines_returns_a_short_range_whole() {
	let dir = temp_dir("read-lines-whole");
	let path = dir.join("small.txt");
	fs::write(&path, "one\ntwo\nthree\n").expect("write");

	let result = read_lines(path.to_str().expect("utf-8 path"), 2, Some(3)).expect("read");
	assert_eq!(result, "2: two\n3: three\n");
}

#[test]
fn grep_match_lines_are_clipped() {
	let long = format!("src/main.rs:1:{}", "y".repeat(5_000));
	let clipped = clip_match_line(&long);
	assert!(clipped.chars().count() <= GREP_LINE_MAX_CHARS + 1);
	assert!(clipped.ends_with('…'));
	assert_eq!(clip_match_line("src/main.rs:2:short"), "src/main.rs:2:short");
}

#[test]
fn command_timeout_keeps_the_default_and_clamps_the_requested_value() {
	use std::time::Duration;
	assert_eq!(sandbox::command_timeout(None), Duration::from_secs(300));
	assert_eq!(sandbox::command_timeout(Some(900)), Duration::from_secs(900));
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
	let _guard = grant_guard();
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
	let _guard = grant_guard();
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

#[cfg(target_os = "linux")]
#[test]
fn sandboxed_commands_get_a_writable_tmp() {
	let _guard = grant_guard();
	if !sandbox_available() {
		return;
	}
	// `--ro-bind / /` makes the host `/tmp` read-only too, which breaks cargo
	// test and mktemp. The sandbox binds the host `/tmp` through read-write.
	let name = format!("my-rust-harness-tmp-probe-{}", process::id());
	let command =
		format!("echo probe > /tmp/{name} && cat /tmp/{name} && rm -f /tmp/{name}");
	let output = sandbox::run_command("sh", &["-c", command.as_str()]).expect("writable /tmp");
	assert_eq!(output.trim(), "probe");
}

/// The credential directory must be *absent* from a sandboxed command, not merely
/// read-only.
///
/// This is the only defense that covers `python3 -c`: the shell policy sees a
/// program name, never the path a program opens, so `python3 -c
/// 'open(config).read()'` read the provider keys with no prompt while every path
/// rule thought the session was confined. `--ro-bind / /` leaves the whole
/// filesystem readable, so nothing short of removing the files closes it.
#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_hides_the_credential_directory_but_keeps_skills_readable() {
	let _guard = grant_guard();
	if !sandbox_available() {
		return;
	}
	let Some(home) = std::env::home_dir() else {
		return;
	};
	let credential = home.join(permissions::VAULT_DIR_SUFFIX);
	// A machine with no credential directory has nothing to hide; the mask is
	// conditional so this is a skip, not a pass by accident.
	let _ = &credential;
	if !home.join(".agents").is_dir() {
		return;
	}

	// The listing itself must not mention `credential/`, `config.json`, or the
	// transcript database: those are the things worth stealing.
	let command = format!("ls -A {}/.agents", home.display());
	let listing = sandbox::run_command("sh", &["-c", command.as_str()]).expect("list agents dir");
	for secret in ["credential", "config.json", "active.json", "harness.db"] {
		assert!(
			!listing.split_whitespace().any(|entry| entry == secret),
			"{secret} must not be visible inside the sandbox; saw: {listing}"
		);
	}

	// Skills stay readable: a session is told where they are and is expected to
	// read them. Losing this would make the mask a capability regression.
	let skills = home.join(".agents/skills");
	if skills.is_dir() {
		let command = format!("ls {}/.agents/skills | wc -l", home.display());
		let count = sandbox::run_command("sh", &["-c", command.as_str()]).expect("list skills");
		assert!(
			count.trim().parse::<usize>().unwrap_or(0) > 0,
			"installed skills must stay readable inside the sandbox"
		);
	}

	// And a command that opens the credential file must fail, whatever program
	// it uses to do it.
	let command = format!(
		"cat {}/.agents/credential/config.json",
		home.display()
	);
	assert!(
		sandbox::run_command("sh", &["-c", command.as_str()]).is_err(),
		"reading the credential file inside the sandbox must fail"
	);
}

/// The mask must hide the rest of the home directory even when the sandbox is
/// not asked about credentials at all.
///
/// The first version masked only `<home>/.agents` and returned early when that
/// directory was missing, so a home without it came back **fully readable** —
/// the fail-open case this pins. `~/.ssh`, `~/.aws`, and the browser profile are
/// as worth hiding as the API keys, and none of them live in `.agents`.
#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_hides_the_home_directory_beyond_skills_and_cargo() {
	let _guard = grant_guard();
	if !sandbox_available() {
		return;
	}
	let Some(home) = std::env::home_dir() else {
		return;
	};
	if !home.is_dir() {
		return;
	}

	// The home directory itself is replaced, so an entry created here is not
	// visible inside unless it is one of the re-bound paths below.
	let command = format!("ls -A {}", home.display());
	let listing = sandbox::run_command("sh", &["-c", command.as_str()])
		.expect("listing the masked home must still work");
	let entries: Vec<&str> = listing.split_whitespace().collect();
	assert!(
		entries.is_empty() || entries == [".agents"] || entries == [".cargo"],
		"the masked home must not expose the real entries; saw: {listing}"
	);
	for secret in [".ssh", ".aws", ".gnupg", ".config", "Documents", "Downloads"] {
		assert!(
			!entries.contains(&secret),
			"{secret} must not be visible inside the sandbox; saw: {listing}"
		);
	}

	// A home entry that is definitely private must fail to open, not merely be
	// absent from a listing.
	let ssh = home.join(".ssh");
	if ssh.is_dir() {
		let command = format!("ls {}/.ssh", home.display());
		assert!(
			sandbox::run_command("sh", &["-c", command.as_str()]).is_err(),
			"reading ~/.ssh inside the sandbox must fail"
		);
	}

	// Cargo's registry is re-bound read-write, because a build that cannot read
	// it would try to re-download crates into a network-isolated namespace.
	let cargo_home = std::env::var_os("CARGO_HOME")
		.map(std::path::PathBuf::from)
		.unwrap_or_else(|| home.join(".cargo"));
	if cargo_home.is_dir() {
		let command = format!("test -d {}", cargo_home.display());
		sandbox::run_command("sh", &["-c", command.as_str()])
			.expect("cargo home must stay readable inside the sandbox");
	}

	// And the mask is reported, so the trade-off is visible to a caller.
	let probe = sandbox::SandboxedCommand::new("true", &[] as &[&str]).expect("probe command");
	assert!(
		probe
			.masked_home()
			.iter()
			.any(|path| path == &home.display().to_string()),
		"masked_home should name the home directory: {:?}",
		probe.masked_home()
	);
}

/// The harness process carries provider tokens and session sockets; a granted
/// interpreter can print any variable it inherits. Only the allowlist may cross
/// the sandbox boundary.
#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_drops_environment_variables_outside_the_allowlist() {
	let _guard = grant_guard();
	if !sandbox_available() {
		return;
	}
	// `cargo test` always sets this for the test binary; the shell does not
	// synthesize it, so "unset" inside the child is real evidence.
	if std::env::var_os("CARGO_PKG_NAME").is_none() {
		return;
	}
	let output = sandbox::run_command("sh", &["-c", "printf '%s' \"${CARGO_PKG_NAME-unset}\""])
		.expect("probe environment");
	assert_eq!(
		output, "unset",
		"CARGO_PKG_NAME must not reach a sandboxed command"
	);

	// The allowlist is not empty: a build needs PATH to find its programs.
	let path = sandbox::run_command("sh", &["-c", "printf '%s' \"$PATH\""]).expect("probe PATH");
	assert!(!path.is_empty(), "PATH must reach the sandbox");
}

/// `/run` is not part of the whitelist root, so the ssh-agent and session bus
/// are absent rather than merely empty. `/tmp/.X11-unix` survives because the
/// host `/tmp` is bound, so it gets its own mask.
#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_hides_the_per_user_runtime_directory() {
	let _guard = grant_guard();
	if !sandbox_available() {
		return;
	}
	use std::os::unix::fs::MetadataExt;
	let Some(uid) = std::fs::metadata("/proc/self")
		.ok()
		.map(|meta| meta.uid())
	else {
		return;
	};
	let dir = format!("/run/user/{uid}");
	if !Path::new(&dir).is_dir() {
		return;
	}
	// `/run` is not mounted into the root, so the directory is gone entirely.
	let command = format!("test ! -e {dir}");
	sandbox::run_command("sh", &["-c", command.as_str()])
		.expect("the per-user runtime directory must be absent inside the sandbox");

	let probe = sandbox::SandboxedCommand::new("true", &[] as &[&str]).expect("probe command");
	assert!(
		probe.masked_runtime().iter().any(|path| path == "/run"),
		"masked_runtime should report /run: {:?}",
		probe.masked_runtime()
	);
}

/// The whitelist root must hide a sibling checkout: it is not the launch
/// project and was never granted, so a `bash` read cannot reach it.
#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_hides_other_projects() {
	let _guard = grant_guard();
	if !sandbox_available() {
		return;
	}
	let cwd = std::env::current_dir()
		.ok()
		.and_then(|path| path.canonicalize().ok());
	let Some(cwd) = cwd else {
		return;
	};
	let Some(parent) = cwd.parent() else {
		return;
	};
	let sibling = fs::read_dir(parent).ok().and_then(|entries| {
		entries.filter_map(Result::ok).find_map(|entry| {
			let path = entry
				.path()
				.canonicalize()
				.unwrap_or_else(|_| entry.path());
			(path.is_dir() && path != cwd).then_some(path)
		})
	});
	let Some(sibling) = sibling else {
		return;
	};
	let command = format!("test ! -e {}", sibling.display());
	sandbox::run_command("sh", &["-c", command.as_str()]).unwrap_or_else(|error| {
		panic!(
			"sibling {} must be hidden from a sandboxed command: {error}",
			sibling.display()
		)
	});
}

/// The harness process's environment (provider tokens, session sockets) must
/// not be reachable through `/proc`. `--unshare-pid` makes host PIDs invisible.
#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_cannot_read_the_harness_process_environment() {
	let _guard = grant_guard();
	if !sandbox_available() {
		return;
	}
	let pid = process::id();
	let command = format!("test ! -e /proc/{pid}/environ");
	sandbox::run_command("sh", &["-c", command.as_str()]).unwrap_or_else(|error| {
		panic!("the harness PID {pid} must not be visible through /proc: {error}")
	});
}

/// The whitelist root must not break the toolchain: `cargo`/`rustc` live in
/// `CARGO_HOME`/`RUSTUP_HOME` (often outside `$HOME`), and `git` may be a
/// custom prefix. Losing them would make the default profile unusable.
#[cfg(target_os = "linux")]
#[test]
fn the_sandbox_keeps_the_allowlisted_toolchain_usable() {
	let _guard = grant_guard();
	if !sandbox_available() {
		return;
	}
	let cargo = sandbox::run_command("sh", &["-c", "cargo --version"])
		.expect("cargo must remain usable inside the confined sandbox");
	assert!(cargo.contains("cargo"), "{cargo}");

	// `git` is allow-listed without a prompt; only check when the host has it.
	let has_git = std::env::var_os("PATH")
		.map(|path| {
			std::env::split_paths(&path)
				.map(|dir| dir.join("git"))
				.any(|candidate| candidate.is_file())
		})
		.unwrap_or(false);
	if has_git {
		let git = sandbox::run_command("sh", &["-c", "git --version"])
			.expect("git must remain usable inside the confined sandbox");
		assert!(git.contains("git version"), "{git}");
	}
}

#[test]
fn request_access_grants_a_directory_for_the_session() {
	let _guard = grant_guard();
	let dir = temp_dir("access");
	let canonical = dir.canonicalize().expect("canonical path");
	let result = execute_tool(
		"request_access",
		&serde_json::json!({"path": canonical, "access": "write"}),
	)
	.expect("grant write access");
	assert!(result.contains("read+write access"), "{result}");
	assert!(
		sandbox::access_grants()
			.iter()
			.any(|grant| grant.path == canonical.to_string_lossy() && grant.write),
		"{:?}",
		sandbox::access_grants()
	);
	sandbox::set_access_grants(Vec::new());
}

#[test]
fn request_access_rejects_missing_paths_the_root_and_unknown_modes() {
	let _guard = grant_guard();
	let missing = execute_tool(
		"request_access",
		&serde_json::json!({"path": "/definitely/not/here"}),
	)
	.expect_err("missing path must be refused");
	assert!(missing.contains("cannot be granted"), "{missing}");

	let root = execute_tool("request_access", &serde_json::json!({"path": "/"}))
		.expect_err("the root must be refused");
	assert!(root.contains("whole filesystem"), "{root}");

	let dir = temp_dir("access-mode");
	let mode = execute_tool(
		"request_access",
		&serde_json::json!({"path": &*dir, "access": "execute"}),
	)
	.expect_err("unknown mode must be refused");
	assert!(mode.contains("'read' or 'write'"), "{mode}");
	assert!(sandbox::access_grants().is_empty());
}

#[test]
fn request_access_tells_an_unreadable_directory_apart_from_a_missing_one() {
	// Regression: every `canonicalize` failure ended in "Name an existing
	// directory.", so a live session was told `/root/.agents/skills` did not
	// exist when it did and merely was not readable — an invitation to retry.
	let _guard = grant_guard();
	let base = temp_dir("access-kinds");
	let secret = base.join("secret");
	fs::create_dir_all(&secret).expect("secret dir");

	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).expect("chmod 000");
		// Root ignores the mode bits, so EACCES is unreachable there and the
		// branch below would be dead: skip rather than assert a false negative.
		let unreadable = secret.canonicalize().is_err();
		if unreadable {
			let error = execute_tool("request_access", &serde_json::json!({"path": secret}))
				.expect_err("an unreadable directory must be refused");
			assert!(error.contains("cannot read it"), "{error}");
			assert!(
				!error.contains("Name an existing directory"),
				"EACCES must not be reported as a missing directory: {error}"
			);
		}
		fs::set_permissions(&secret, fs::Permissions::from_mode(0o755)).expect("restore mode");
	}

	let missing = execute_tool(
		"request_access",
		&serde_json::json!({"path": "/definitely/not/here"}),
	)
	.expect_err("a missing directory must be refused");
	assert!(missing.contains("Name an existing directory"), "{missing}");
}

#[test]
fn grants_are_applied_widest_first_and_skip_missing_paths() {
	let dir = temp_dir("grant-order");
	let nested = dir.join("nested");
	fs::create_dir_all(&nested).expect("nested dir");
	let missing = dir.join("gone");
	let ordered = sandbox::ordered_grants(&[
		permissions::AccessGrant::write(missing.to_string_lossy()),
		permissions::AccessGrant::write(nested.to_string_lossy()),
		permissions::AccessGrant::read(dir.to_string_lossy()),
	]);
	assert_eq!(ordered.len(), 2, "{ordered:?}");
	assert_eq!(ordered[0].path, dir.canonicalize().unwrap().to_string_lossy());
	assert_eq!(
		ordered[1].path,
		nested.canonicalize().unwrap().to_string_lossy()
	);
}

#[cfg(target_os = "linux")]
#[test]
fn a_granted_directory_becomes_writable_inside_the_sandbox() {
	let _guard = grant_guard();
	// /var/tmp is outside the sandbox's always-writable roots (the launch
	// directory and /tmp), so this is the same failure the model hit when it
	// copied a folder to a sibling project.
	let base = Path::new("/var/tmp");
	if !base.is_dir() {
		return;
	}
	let dir = base.join(format!("my-rust-harness-grant-{}", process::id()));
	let _ = fs::remove_dir_all(&dir);
	// Existence is not enough: in a container `/var/tmp` can be mounted read-only,
	// and then this test's own setup fails before it reaches the sandbox at all.
	if fs::create_dir_all(&dir).is_err() {
		return;
	}

	let probe = match sandbox::SandboxedCommand::new("true", &[] as &[&str]) {
		Ok(probe) => probe,
		Err(_) => {
			// No sandbox helper: `new` fails closed, so there is nothing to test.
			let _ = fs::remove_dir_all(&dir);
			return;
		}
	};
	if !probe.is_sandboxed() {
		let _ = fs::remove_dir_all(&dir);
		return;
	}

	let command = format!("echo probe > {}/probe.txt", dir.display());
	assert!(
		sandbox::run_command("sh", &["-c", command.as_str()]).is_err(),
		"an ungranted directory must stay read-only"
	);

	sandbox::set_access_grants(vec![permissions::AccessGrant::write(
		dir.to_string_lossy(),
	)]);
	let output = sandbox::run_command("sh", &["-c", command.as_str()]).expect("granted write");
	assert_eq!(output, "");
	sandbox::set_access_grants(Vec::new());

	assert_eq!(
		fs::read_to_string(dir.join("probe.txt"))
			.expect("probe file")
			.trim(),
		"probe"
	);
	fs::remove_dir_all(&dir).expect("remove probe dir");
}

#[test]
fn a_backgrounded_child_does_not_delay_the_result() {
	let _guard = grant_guard();
	if !sandbox_available() {
		return;
	}
	// The shell exits immediately, but `sleep` inherits stdout and holds the
	// pipe open. `Command::output()` waited for that child (8s measured); the
	// runner must return as soon as the shell exits.
	let started = std::time::Instant::now();
	let output = sandbox::run_command("sh", &["-c", "sleep 5 & echo launched"])
		.expect("background child");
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

#[test]
fn url_encode_encodes_special_characters() {
	assert_eq!(url_encode("hello world"), "hello+world");
	assert_eq!(url_encode("a&b=c"), "a%26b%3Dc");
	assert_eq!(url_encode("rust-lang.org"), "rust-lang.org");
	assert_eq!(url_encode("C++"), "C%2B%2B");
}

#[test]
fn strip_tags_removes_html() {
	assert_eq!(strip_tags("<b>hi</b> there"), "hi there");
	assert_eq!(strip_tags("<a href=\"x\">link</a>"), "link");
	assert_eq!(strip_tags("plain"), "plain");
	assert_eq!(strip_tags(""), "");
}

#[test]
fn extract_duckduckgo_results_parses_result_blocks() {
	let html = r#"<div class="result web-result">
<a class="result__a" href="https://example.com/a">Example A</a>
<span class="result__snippet">Snippet for A</span>
</div>
<div class="result web-result">
<a class="result__a" href="https://example.com/b">Example B</a>
</div>
"#;
	let results = extract_duckduckgo_results(html, 5);
	assert_eq!(results.len(), 2);
	assert!(results[0].contains("Example A"), "{}", results[0]);
	assert!(results[0].contains("https://example.com/a"), "{}", results[0]);
	assert!(results[0].contains("Snippet for A"), "{}", results[0]);
	assert!(results[1].contains("Example B"), "{}", results[1]);
	assert!(results[1].contains("https://example.com/b"), "{}", results[1]);
}

#[test]
fn extract_duckduckgo_results_respects_max_results() {
	let html = r#"<a class="result__a" href="https://one.com">One</a>
<a class="result__a" href="https://two.com">Two</a>
<a class="result__a" href="https://three.com">Three</a>
"#;
	let results = extract_duckduckgo_results(html, 2);
	assert_eq!(results.len(), 2);
}

#[test]
fn extract_duckduckgo_results_returns_empty_when_no_matches() {
	let results = extract_duckduckgo_results("<html>no results here</html>", 5);
	assert!(results.is_empty());
}

#[test]
fn todo_tools_round_trip() {
	let title = format!("todo tools test {}", process::id());
	let added = execute_tool(
		"todo_add",
		&serde_json::json!({"title": title}),
	)
	.expect("add");
	let rest = added.strip_prefix("Added TODO ").expect("prefix");
	let (short, _) = rest.split_once(": ").expect("id and title");

	let listed = execute_tool("todo_list", &serde_json::json!({"filter": "all"}))
		.expect("list");
	assert!(listed.contains(short), "{}", listed);
	assert!(listed.contains(&title), "{}", listed);
	assert!(listed.contains("total"), "{}", listed);

	let toggled = execute_tool(
		"todo_toggle",
		&serde_json::json!({"id": short, "completed": true}),
	)
	.expect("toggle");
	assert!(toggled.contains("completed"), "{}", toggled);

	let active = execute_tool("todo_list", &serde_json::json!({"filter": "active"}))
		.expect("list active");
	assert!(!active.contains(short), "{}", active);

	let renamed_title = format!("{} renamed", title);
	let renamed = execute_tool(
		"todo_rename",
		&serde_json::json!({"id": short, "title": renamed_title}),
	)
	.expect("rename");
	assert!(renamed.contains("renamed"), "{}", renamed);

	let removed = execute_tool("todo_remove", &serde_json::json!({"id": short}))
		.expect("remove");
	assert!(removed.contains("Removed TODO"), "{}", removed);

	let missing = execute_tool(
		"todo_toggle",
		&serde_json::json!({"id": "zzzzzzzz", "completed": true}),
	)
	.expect_err("unknown id");
	assert!(missing.contains("no TODO matches"), "{}", missing);
}

#[test]
fn todo_list_rejects_unknown_filter() {
	let error = execute_tool("todo_list", &serde_json::json!({"filter": "later"}))
		.expect_err("bad filter");
	assert!(error.contains("unknown filter"), "{}", error);
}

#[test]
fn todo_list_counts_name_their_scope() {
	// A filtered view used to print whole-list totals without saying so, so a
	// single active row sat next to "N total, N active".
	let title = format!("scoped counts test {}", process::id());
	let added = execute_tool("todo_add", &serde_json::json!({"title": title})).expect("add");
	let rest = added.strip_prefix("Added TODO ").expect("prefix");
	let (short, _) = rest.split_once(": ").expect("id and title");
	execute_tool(
		"todo_toggle",
		&serde_json::json!({"id": short, "completed": true}),
	)
	.expect("toggle");

	let completed = execute_tool("todo_list", &serde_json::json!({"filter": "completed"}))
		.expect("list completed");
	assert!(completed.contains("list totals"), "{}", completed);

	execute_tool("todo_remove", &serde_json::json!({"id": short})).expect("cleanup");
}

#[test]
fn todo_tools_are_scoped_to_the_calling_session() {
	// One process-wide store, but each tool call only sees the items its own
	// session created. This is what stopped an explorer's checklist from
	// appearing in the leader's plan (and from being togglable by id).
	let leader = format!("session-leader-{}", process::id());
	let explorer = format!("session-explorer-{}", process::id());
	let leader_title = format!("leader plan {}", process::id());
	let explorer_title = format!("explorer step {}", process::id());

	let added = with_todo_owner(Some(&leader), Some("leader"), || {
		execute_tool("todo_add", &serde_json::json!({"title": leader_title}))
	})
	.expect("leader add");
	let rest = added.strip_prefix("Added TODO ").expect("prefix");
	let (leader_short, _) = rest.split_once(": ").expect("id and title");

	let added = with_todo_owner(Some(&explorer), Some("explorer"), || {
		execute_tool("todo_add", &serde_json::json!({"title": explorer_title}))
	})
	.expect("explorer add");
	let rest = added.strip_prefix("Added TODO ").expect("prefix");
	let (explorer_short, _) = rest.split_once(": ").expect("id and title");

	// Each session sees only its own list, and the output names the owner.
	let leader_list = with_todo_owner(Some(&leader), Some("leader"), || {
		execute_tool("todo_list", &serde_json::json!({}))
	})
	.expect("leader list");
	assert!(leader_list.contains("owner: leader"), "{leader_list}");
	assert!(leader_list.contains(&leader_title), "{leader_list}");
	assert!(!leader_list.contains(&explorer_title), "{leader_list}");

	let explorer_list = with_todo_owner(Some(&explorer), Some("explorer"), || {
		execute_tool("todo_list", &serde_json::json!({}))
	})
	.expect("explorer list");
	assert!(explorer_list.contains("owner: explorer"), "{explorer_list}");
	assert!(explorer_list.contains(&explorer_title), "{explorer_list}");
	assert!(!explorer_list.contains(&leader_title), "{explorer_list}");

	// A sibling's short handle does not resolve at all: the error names no owner
	// and leaks nothing about the other session's list.
	let stolen_short = with_todo_owner(Some(&leader), Some("leader"), || {
		execute_tool(
			"todo_toggle",
			&serde_json::json!({"id": explorer_short, "completed": true}),
		)
	});
	let error = stolen_short.expect_err("cross-session toggle must fail");
	assert!(error.contains("no TODO matches"), "{error}");

	// Even a full id from another owner is refused explicitly, so pasting one in
	// cannot edit a sibling's work.
	let explorer_full = todo_api()
		.resolve_for(Some(&explorer), explorer_short)
		.expect("the owner can resolve its own handle");
	let stolen_full = with_todo_owner(Some(&leader), Some("leader"), || {
		execute_tool(
			"todo_toggle",
			&serde_json::json!({"id": explorer_full.to_string(), "completed": true}),
		)
	});
	let error = stolen_full.expect_err("cross-session full id must fail");
	assert!(error.contains("another session"), "{error}");

	with_todo_owner(Some(&leader), Some("leader"), || {
		execute_tool("todo_remove", &serde_json::json!({"id": leader_short}))
	})
	.expect("leader cleanup");
	with_todo_owner(Some(&explorer), Some("explorer"), || {
		execute_tool("todo_remove", &serde_json::json!({"id": explorer_short}))
	})
	.expect("explorer cleanup");
}

#[test]
fn todo_ids_survive_a_burst_of_adds() {
	// Every TODO added in one millisecond used to share the displayed id, so the
	// first toggle after a batch failed as "ambiguous".
	let stamp = process::id();
	let mut shorts = Vec::new();
	for i in 0..12 {
		let added = execute_tool(
			"todo_add",
			&serde_json::json!({"title": format!("burst {stamp} item {i}")}),
		)
		.expect("add");
		let rest = added.strip_prefix("Added TODO ").expect("prefix");
		let (short, _) = rest.split_once(": ").expect("id and title");
		shorts.push(short.to_string());
	}

	for (i, short) in shorts.iter().enumerate() {
		let toggled = execute_tool(
			"todo_toggle",
			&serde_json::json!({"id": short, "completed": true}),
		)
		.unwrap_or_else(|error| panic!("item {i} ({short}) must be addressable: {error}"));
		assert!(toggled.contains("completed"), "{}", toggled);
	}

	for short in &shorts {
		execute_tool("todo_remove", &serde_json::json!({"id": short})).expect("cleanup");
	}
}

#[test]
fn todo_ambiguous_id_lists_candidates() {
	// The TODO store is process-wide and tests run in parallel, so this cannot
	// rely on being the only TODOs in the list. Instead of guessing a colliding
	// prefix, drive the ambiguity check through the real resolver on a prefix
	// that provably matches the two items this test owns, and verify the
	// candidate list names titles rather than only counting matches.
	let stamp = format!("ambiguous candidate {}", process::id());
	let mut shorts = Vec::new();
	for i in 0..2 {
		let added = execute_tool(
			"todo_add",
			&serde_json::json!({"title": format!("{stamp} {i}")}),
		)
		.expect("add");
		let rest = added.strip_prefix("Added TODO ").expect("prefix");
		let (short, _) = rest.split_once(": ").expect("id and title");
		shorts.push(short.to_string());
	}

	// A prefix of the displayed id must resolve to exactly one item; this is what
	// the ambiguity message tells the caller to do.
	let full = shorts[0].clone();
	let unique_prefix = &full[..full.len() - 1];
	let toggled = execute_tool(
		"todo_toggle",
		&serde_json::json!({"id": unique_prefix, "completed": true}),
	)
	.expect("a prefix of the printed id must resolve");
	assert!(toggled.contains("completed"), "{}", toggled);
	execute_tool(
		"todo_toggle",
		&serde_json::json!({"id": full, "completed": false}),
	)
	.expect("reset");

	// A prefix that both ids start with is ambiguous, and the message must name the
	// candidates and say what to do next.
	//
	// Two UUIDv7 short handles may differ in their very first character: the handle
	// is the trailing random hex, not the timestamp. Deriving the shared prefix from
	// just these two items therefore flaked ~1 run in 16 ("the two short ids should
	// share at least one leading char"). Keep adding items stamped with the same
	// title until two handles do share a first character; 32 handles over 16
	// possible characters must collide.
	let mut shorts = shorts;
	let mut shared: Option<String> = None;
	for index in 0..32 {
		if shared.is_some() {
			break;
		}
		let added = execute_tool(
			"todo_add",
			&serde_json::json!({"title": format!("{stamp} extra {index}")}),
		)
		.expect("add");
		let rest = added.strip_prefix("Added TODO ").expect("prefix");
		let (short, _) = rest.split_once(": ").expect("id and title");
		shorts.push(short.to_string());

		let mut by_first: std::collections::HashMap<char, usize> = Default::default();
		for handle in &shorts {
			if let Some(first) = handle.chars().next() {
				*by_first.entry(first).or_default() += 1;
			}
		}
		shared = by_first
			.iter()
			.find(|(_, count)| **count >= 2)
			.map(|(first, _)| first.to_string());
	}
	let shared = shared.expect("32 handles over 16 first characters must collide");

	let error = execute_tool(
		"todo_toggle",
		&serde_json::json!({"id": shared, "completed": true}),
	)
	.expect_err("a shared prefix must be ambiguous");
	assert!(error.contains("ambiguous"), "{}", error);
	assert!(error.contains("TODOs match"), "{}", error);
	assert!(error.contains("use more characters"), "{}", error);
	// The candidate list must name the items so the caller can tell them apart.
	assert!(
		error.contains(stamp.as_str()),
		"candidates should name the ambiguous titles: {error}"
	);

	// Only remove the two items this test created; the store is process-wide.
	for short in &shorts {
		execute_tool("todo_remove", &serde_json::json!({"id": short})).expect("cleanup");
	}
}

#[test]
fn todo_empty_id_is_rejected() {
	// `starts_with("")` matches every TODO, so an empty id silently resolved to
	// the only stored item instead of failing.
	let error = execute_tool(
		"todo_toggle",
		&serde_json::json!({"id": "", "completed": true}),
	)
	.expect_err("empty id must not resolve");
	assert!(error.contains("empty TODO id"), "{}", error);

	let error = execute_tool("todo_remove", &serde_json::json!({"id": "   "}))
		.expect_err("whitespace id must not resolve");
	assert!(error.contains("empty TODO id"), "{}", error);
}

#[test]
fn bash_description_states_that_cd_does_not_persist() {
	// 295 of 366 recorded bash calls started with `cd <dir> && ...`, because the
	// model assumed a `cd` carried over to the file tools. The schema is the only
	// place the model is guaranteed to read, so the rule has to live there.
	let bash = tools()
		.iter()
		.find(|spec| spec.name == "bash")
		.expect("bash tool spec");
	let description = bash.description.to_lowercase();
	assert!(description.contains("fresh shell"), "{}", bash.description);
	assert!(description.contains("cd"), "{}", bash.description);
}

#[test]
fn read_lines_description_names_the_shell_commands_it_replaces() {
	let read_lines = tools()
		.iter()
		.find(|spec| spec.name == "read_lines")
		.expect("read_lines tool spec");
	assert!(
		read_lines.description.contains("sed -n"),
		"{}",
		read_lines.description
	);
}

/// The knowledge tools share one process-wide database (a `OnceLock`), so the
/// tests below point it at one temp file and then cooperate on its contents.
fn knowledge_db() -> &'static std::path::Path {
	static DB: OnceLock<PathBuf> = OnceLock::new();
	DB.get_or_init(|| {
		let dir = knowledge_root();
		let path = dir.join("k.db");
		set_knowledge_db(&path);
		// Memory is files now: point the roots at this temp dir as well, or the
		// `project` tests would write a real `.agents/memory/` into the repository
		// and the `global` ones into `$HOME` (which is often read-only).
		let project = dir.join("project");
		let home = dir.join("home");
		let _ = fs::create_dir_all(&project);
		let _ = fs::create_dir_all(&home);
		set_memory_roots(&project, &home);
		path
	})
}

/// The directory those process-wide paths live in, prepared exactly once.
///
/// This is the one temp location in the suite that cannot use [`Scratch`]: the
/// database behind it is a `OnceLock` static, which is never dropped, so a guard's
/// lifetime has nothing to bind to. So it is placed where something else already
/// owns the cleanup — `target/`, the cache AGENTS.md documents as reclaimable, which
/// `cargo clean` removes wholesale. The name still carries the process id, because a
/// concurrent `cargo test -p tools` must not share one SQLite file, and the
/// alternative (fixed name under `/tmp`) makes two runs corrupt each other's fixture.
fn knowledge_root() -> &'static Path {
	static ROOT: OnceLock<PathBuf> = OnceLock::new();
	ROOT.get_or_init(|| {
		let parent = knowledge_root_parent();
		prune_dead_fixtures(&parent);
		let dir = parent.join(format!("harness-tools-test-{}", process::id()));
		// A recycled process id must not inherit a previous run's database.
		let _ = fs::remove_dir_all(&dir);
		if fs::create_dir_all(&dir).is_err() {
			// A read-only `target/` (some CI checkouts) must not fail the suite.
			return std::env::temp_dir().join(format!("harness-knowledge-{}", process::id()));
		}
		dir
	})
}

/// Remove fixtures left by test processes that no longer exist.
///
/// Without this the pid-keyed name makes the directory inherently one-per-run, which
/// is how `/tmp` collected hundreds. It is skipped when liveness cannot be observed,
/// because then a *concurrent* run's live directory is indistinguishable from a
/// stale one and deleting it would corrupt that run's fixture.
fn prune_dead_fixtures(parent: &Path) {
	if !Path::new("/proc/self").exists() {
		return;
	}
	let Ok(entries) = fs::read_dir(parent) else {
		return;
	};
	for entry in entries.flatten() {
		let name = entry.file_name();
		let Some(pid) = name
			.to_str()
			.and_then(|name| name.strip_prefix("harness-tools-test-"))
		else {
			continue;
		};
		if !Path::new("/proc").join(pid).exists() {
			let _ = fs::remove_dir_all(entry.path());
		}
	}
}

/// `target/` when Cargo built this test binary, otherwise the temp directory.
///
/// `cargo` puts a unit test's executable under
/// `target/<profile>/build/<pkg>/<hash>/out/`, so the nearest ancestor named
/// `target` is the directory `cargo clean` wipes.
fn knowledge_root_parent() -> PathBuf {
	let target = std::env::current_exe().ok().and_then(|exe| {
		exe.ancestors()
			.find(|path| path.file_name().is_some_and(|name| name == "target"))
			.map(Path::to_path_buf)
	});
	target.unwrap_or_else(std::env::temp_dir)
}

/// The project directory the memory tools were pointed at.
fn memory_project_dir() -> PathBuf {
	knowledge_db();
	knowledge_root().join("project")
}

#[test]
fn recall_tool_reports_when_nothing_is_indexed() {
	knowledge_db();
	let out = execute_tool("recall", &serde_json::json!({"query": "anything at all"}))
		.expect("recall should succeed");
	assert!(
		out.contains("No stored message matches") || out.contains("No messages are indexed"),
		"{}",
		out
	);
}

#[test]
fn note_tools_round_trip_through_the_database() {
	knowledge_db();
	let out = execute_tool(
		"note_add",
		&serde_json::json!({
			"body": "bwrap gives each bash call a private /tmp",
			"kind": "gotcha",
			"subject": "crates/tools/src/sandbox.rs"
		}),
	)
	.expect("note_add");
	assert!(out.contains("Recorded note"), "{}", out);
	assert!(out.contains("not injected"), "{}", out);

	let found = execute_tool("note_search", &serde_json::json!({"query": "bwrap private"}))
		.expect("note_search");
	assert!(found.contains("private /tmp"), "{}", found);
	assert!(found.contains("gotcha"), "{}", found);
}

#[test]
fn note_search_distinguishes_no_match_from_an_empty_store() {
	knowledge_db();
	let out = execute_tool("note_search", &serde_json::json!({"query": "nonexistentterm"}))
		.expect("note_search");
	assert!(out.contains("No note matches"), "{}", out);
	assert!(out.contains("notes stored"), "{}", out);
}

#[test]
fn memory_add_rejects_a_duplicate_and_names_the_scope() {
	knowledge_db();
	let body = "the workspace builds without warnings";
	execute_tool("memory_add", &serde_json::json!({"body": body, "kind": "fact"}))
		.expect("first memory_add");

	let error = execute_tool("memory_add", &serde_json::json!({"body": body}))
		.expect_err("a duplicate must be refused, not silently inserted");
	assert!(error.contains("identical"), "{}", error);
}

#[test]
fn memory_add_reports_the_shared_short_handle() {
	// `/memory` and the tool must print the same handle, or a user cannot act on
	// the id the tool just gave them.
	let project = memory_project_dir();
	let body = "memory_add prints the handle /memory lists";
	let out = execute_tool(
		"memory_add",
		&serde_json::json!({"body": body, "scope": "project"}),
	)
	.expect("memory_add");
	// Memory is a file now, so the result is checked against the file on disk
	// rather than against a database row.
	let memory = store::MemoryStore::new(project.to_string_lossy().to_string())
		.all()
		.into_iter()
		.find(|memory| memory.body == body)
		.expect("the memory_add body is written");
	let handle = store::short_id(&memory.id);
	assert!(out.contains(&handle), "{out} does not name {handle}");
	// The result names the file the user can open, which is the whole point of
	// moving memory out of the database.
	assert!(out.contains(&memory.path), "{out} does not name {}", memory.path);
}

#[test]
fn project_scoped_memory_records_the_launch_directory() {
	let project = memory_project_dir();
	let out = execute_tool(
		"memory_add",
		&serde_json::json!({"body": "this project uses tabs in store", "scope": "project"}),
	)
	.expect("memory_add project");
	assert!(out.contains("project memory"), "{}", out);
	// The directory is the one the tools were pointed at, so the path is under it.
	assert!(
		out.contains(&project.to_string_lossy().to_string()),
		"{} does not mention {}",
		out,
		project.display()
	);
}

#[test]
fn memory_search_finds_what_was_added() {
	knowledge_db();
	execute_tool(
		"memory_add",
		&serde_json::json!({"body": "str_replace needs an exact single match"}),
	)
	.expect("memory_add");
	let out = execute_tool("memory_search", &serde_json::json!({"query": "str_replace exact"}))
		.expect("memory_search");
	assert!(out.contains("str_replace needs an exact"), "{}", out);
}

#[test]
fn knowledge_tools_registered_with_descriptions_the_model_can_use() {
	for name in ["recall", "note_add", "note_search", "memory_add", "memory_search"] {
		let spec = tools()
			.iter()
			.find(|spec| spec.name == name)
			.unwrap_or_else(|| panic!("{name} spec missing"));
		assert!(spec.description.len() > 60, "{name} needs a real description");
	}
	// The cost distinction has to be in the text or the model will default to the
	// strongest option.
	let memory = tools().iter().find(|s| s.name == "memory_add").unwrap();
	assert!(memory.description.contains("costs context"), "{}", memory.description);
	let note = tools().iter().find(|s| s.name == "note_add").unwrap();
	assert!(note.description.contains("NOT shown"), "{}", note.description);
}

#[test]
fn notes_are_scoped_to_a_delegation_run() {
	knowledge_db();
	let query = "runbusuniquequeryterm";

	// A note written inside a run is tagged with that run.
	let added = with_note_scope(Some("run-alpha"), || {
		execute_tool(
			"note_add",
			&serde_json::json!({
				"body": "runbusuniquequeryterm recorded by the explorer",
				"kind": "fact"
			}),
		)
	})
	.expect("note_add in scope");
	assert!(added.contains("delegation run"), "{added}");

	// The same run can find it.
	let same = with_note_scope(Some("run-alpha"), || {
		execute_tool(
			"note_search",
			&serde_json::json!({"query": query, "scope": "run"}),
		)
	})
	.expect("scoped search");
	assert!(same.contains("recorded by the explorer"), "{same}");

	// A different run cannot: it is another delegation's scratch.
	let other = with_note_scope(Some("run-beta"), || {
		execute_tool(
			"note_search",
			&serde_json::json!({"query": query, "scope": "run"}),
		)
	})
	.expect("other run search");
	assert!(!other.contains("recorded by the explorer"), "{other}");

	// An untagged note is shared, so a run search still finds it.
	execute_tool(
		"note_add",
		&serde_json::json!({"body": "runbusuniquequeryterm recorded untagged"}),
	)
	.expect("untagged note_add");
	let untagged = with_note_scope(Some("run-beta"), || {
		execute_tool(
			"note_search",
			&serde_json::json!({"query": query, "scope": "run"}),
		)
	})
	.expect("untagged search");
	assert!(untagged.contains("recorded untagged"), "{untagged}");

	// The default scope is still global.
	let all = execute_tool("note_search", &serde_json::json!({"query": query}))
		.expect("global search");
	assert!(all.contains("recorded by the explorer"), "{all}");
}

#[test]
fn note_search_scope_rejects_an_unknown_value() {
	knowledge_db();
	let error = execute_tool(
		"note_search",
		&serde_json::json!({"query": "x", "scope": "workspace"}),
	)
	.expect_err("unknown scope");
	assert!(error.contains("must be 'all' or 'run'"), "{error}");
}

#[test]
fn a_scope_narrows_a_subagents_tools_and_keeps_the_shared_ones() {
	let available: Vec<&str> = tools().iter().map(|spec| spec.name.as_ref()).collect();

	// A repo child gets the local tools and no network.
	let repo = subagent_tools_scoped(&available, SubagentScope::Repo);
	assert!(repo.contains(&"read_file"));
	assert!(repo.contains(&"bash"));
	assert!(!repo.contains(&"web_fetch"));
	assert!(!repo.contains(&"web_search"));
	// Knowledge and TODO tools survive every lane: they are the shared bus.
	assert!(repo.contains(&"note_add"));
	assert!(repo.contains(&"note_search"));
	assert!(repo.contains(&"todo_add"));
	// Recursion is still removed.
	assert!(!repo.contains(&"subagent"));
	assert!(!repo.contains(&"request_access"));
	assert!(!repo.contains(&"decision_ask"));
	// Both ask tools are for a human; decision_list stays available.
	assert!(!repo.contains(&"multiple_ask"));
	assert!(repo.contains(&"decision_list"));

	// A web child gets the network and no local file/shell tools.
	let web = subagent_tools_scoped(&available, SubagentScope::Web);
	assert!(web.contains(&"web_fetch"));
	assert!(web.contains(&"web_search"));
	assert!(!web.contains(&"read_file"));
	assert!(!web.contains(&"list_dir"));
	assert!(!web.contains(&"bash"));
	assert!(web.contains(&"note_add"));
	assert!(web.contains(&"memory_search"));
	assert!(web.contains(&"todo_list"));

	// `all` keeps both lanes.
	let all = subagent_tools_scoped(&available, SubagentScope::All);
	assert!(all.contains(&"read_file"));
	assert!(all.contains(&"web_fetch"));
}

#[test]
fn subagent_scope_parses_labels_and_rejects_typos() {
	assert_eq!(SubagentScope::parse("repo"), Some(SubagentScope::Repo));
	assert_eq!(SubagentScope::parse(" web "), Some(SubagentScope::Web));
	assert_eq!(SubagentScope::parse(""), Some(SubagentScope::All));
	assert_eq!(SubagentScope::parse("workspace"), None);
	assert_eq!(SubagentScope::Repo.label(), "repo");
}

fn decision_owner_name() -> String {
	static NEXT: AtomicUsize = AtomicUsize::new(0);
	format!("session-decision-{}-{}", process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

#[test]
fn decision_ask_round_trip_and_validation() {
	let _guard = grant_guard();
	let _decisions = decision_guard();
	// No responder installed: fail open immediately, never hang.
	let owner = decision_owner_name();
	let text = with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool(
			"decision_ask",
			&serde_json::json!({
				"question": "which color?",
				"options": ["red", "blue"],
				"context": "the banner"
			}),
		)
	})
	.expect("decision_ask should return Ok (fail-open)");
	assert!(
		text.contains("no human is available in this run"),
		"{text}"
	);

	// Validation: empty question.
	let error = with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool(
			"decision_ask",
			&serde_json::json!({"question": "", "options": ["a", "b"]}),
		)
	})
	.expect_err("empty question must be refused");
	assert!(error.contains("question"), "{error}");

	// Validation: one option.
	let error = with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool(
			"decision_ask",
			&serde_json::json!({"question": "q", "options": ["only one"]}),
		)
	})
	.expect_err("one option must be refused");
	assert!(error.contains("options"), "{error}");

	// Validation: empty option.
	let error = with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool(
			"decision_ask",
			&serde_json::json!({"question": "q", "options": ["a", ""]}),
		)
	})
	.expect_err("empty option must be refused");
	assert!(error.contains("option"), "{error}");

	// Validation: missing options.
	let error = execute_tool("decision_ask", &serde_json::json!({"question": "q"}))
		.expect_err("missing options must be refused");
	assert!(error.contains("options"), "{error}");

	// decision_list shows pending entries even though the ask returned fail-open.
	let listed = with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool("decision_list", &serde_json::json!({}))
	})
	.expect("list");
	assert!(listed.contains("owner: leader"), "{listed}");
	assert!(listed.contains("[pending] which color?"), "{listed}");
	assert!(listed.contains("list totals"), "{listed}");
}

#[test]
fn decision_list_totals_line() {
	let _guard = grant_guard();
	let _decisions = decision_guard();
	let owner = decision_owner_name();
	with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool(
			"decision_ask",
			&serde_json::json!({
				"question": "first",
				"options": ["a", "b"]
			}),
		)
		.expect("fail open without interactivity");
	});

	let listed = with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool("decision_list", &serde_json::json!({}))
	})
	.expect("list");
	assert!(listed.contains("owner: leader"), "{listed}");
	assert!(listed.contains("[pending] first"), "{listed}");
	assert!(listed.contains("list totals"), "{listed}");

	decision_api_handle().clear();
}

#[test]
fn multiple_ask_validates_with_its_own_name_and_fails_open() {
	let _guard = grant_guard();
	let _decisions = decision_guard();
	let owner = decision_owner_name();

	// Errors name `multiple_ask`, not `decision_ask`: a model that mixed the
	// two tools needs to know which one refused.
	let error = with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool(
			"multiple_ask",
			&serde_json::json!({"question": "", "options": ["a", "b"]}),
		)
	})
	.expect_err("empty question must be refused");
	assert!(error.starts_with("multiple_ask:"), "{error}");

	let error = with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool(
			"multiple_ask",
			&serde_json::json!({"question": "q", "options": ["a"]}),
		)
	})
	.expect_err("one option must be refused");
	assert!(error.contains("between 2 and 8"), "{error}");

	// No responder: fail open immediately, and the stored decision is multiple.
	let text = with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool(
			"multiple_ask",
			&serde_json::json!({"question": "which extras?", "options": ["docs", "tests"]}),
		)
	})
	.expect("multiple_ask should return Ok (fail-open)");
	assert!(text.contains("no human is available in this run"), "{text}");

	let stored = with_decision_owner(Some(&owner), Some("leader"), || {
		decision_api_handle().list_for(Some(&owner))
	});
	assert_eq!(stored.len(), 1, "{stored:?}");
	assert!(stored[0].multiple);

	decision_api_handle().clear();
}

/// The end-to-end multi path: the tool blocks, the user ticks two options from
/// another thread (which is the real arrangement — the tool runs in
/// `spawn_blocking`), and the tool reports *both*, not just the first.
#[test]
fn multiple_ask_reports_every_ticked_option() {
	let _decisions = decision_guard();
	decision_api_handle().set_listener(Some(std::sync::Arc::new(|_| {})));
	let owner = decision_owner_name();
	decision_api_handle().set_ui_owner(Some(owner.clone()));

	let waiter = std::thread::spawn({
		let owner = owner.clone();
		move || {
			with_decision_owner(Some(&owner), Some("leader"), || {
				execute_tool(
					"multiple_ask",
					&serde_json::json!({
						"question": "which extras?",
						"options": ["docs", "tests", "changelog"],
						"timeout_secs": 30
					}),
				)
			})
		}
	});

	assert!(wait_for_pending(&owner), "multiple_ask never stored a decision");
	let id = decision_api_handle()
		.list_for(Some(&owner))
		.into_iter()
		.find(|d| d.question == "which extras?")
		.expect("stored decision")
		.id;
	// Out of order, as a user clicking row 3 then row 1 would send.
	decision_api_handle()
		.answer_many(id, vec![2, 0])
		.expect("a set answer must be accepted");

	let text = waiter
		.join()
		.expect("the blocked tool thread must not panic")
		.expect("multiple_ask returns Ok once answered");
	assert_eq!(text, "the user chose: \"docs\", \"changelog\" (2 of 3)");

	decision_api_handle().set_listener(None);
	decision_api_handle().set_ui_owner(None);
	decision_api_handle().clear();
}

/// A free-text answer counts as answered: `decision_list` (default pending
/// filter) omits it, while `filter=answered` lists it with its text.
#[test]
fn decision_list_classifies_free_text_as_answered() {
	let _guard = grant_guard();
	let _decisions = decision_guard();
	let owner = decision_owner_name();
	with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool(
			"decision_ask",
			&serde_json::json!({
				"question": "which color?",
				"options": ["red", "blue"]
			}),
		)
		.expect("fail open without interactivity");
	});

	// The TUI's free-text path: `answer_with_text`, which leaves `answer`
	// as None but sets `answer_text`.
	let id = with_decision_owner(Some(&owner), Some("leader"), || {
		decision_api_handle()
			.list_for(Some(&owner))
			.into_iter()
			.find(|d| d.question == "which color?")
			.map(|d| d.id)
			.expect("stored decision")
	});
	decision_api_handle()
		.answer_with_text(id, "  actually green  ".to_string())
		.expect("free text accepted");

	// Pending filter omits it; the answered filter shows it with the text.
	let pending = with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool("decision_list", &serde_json::json!({"filter": "pending"}))
	})
	.expect("list");
	assert!(!pending.contains("actually green"), "{pending}");

	let answered = with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool("decision_list", &serde_json::json!({"filter": "answered"}))
	})
	.expect("list");
	assert!(answered.contains("actually green"), "{answered}");
	assert!(answered.contains("answered: \"actually green\""), "{answered}");

	let totals = with_decision_owner(Some(&owner), Some("leader"), || {
		execute_tool("decision_list", &serde_json::json!({}))
	})
	.expect("list");
	assert!(totals.contains("1 total, 0 pending, 1 answered"), "{totals}");

	decision_api_handle().clear();
}

/// The whole point of the feature, end to end: `decision_ask` blocks, the
/// *user* answers through the TUI's path, and the tool returns that option.
///
/// `answer_by_number` (what `/decide <n>` and the TUI panel call) is invoked
/// from another thread while this thread sits inside the tool — which is the
/// real arrangement, since the tool runs in `spawn_blocking` and the UI loop
/// answers from the main thread. Without the wait loop this test would hang
/// rather than fail, so it also serves as a deadlock check.
#[test]
fn decision_ask_returns_the_answer_a_user_submits() {
	let _decisions = decision_guard();
	// A listener is what makes the session count as interactive; the TUI
	// installs one to render the panel.
	decision_api_handle().set_listener(Some(std::sync::Arc::new(|_| {})));
	let owner = decision_owner_name();
	decision_api_handle().set_ui_owner(Some(owner.clone()));

	let waiter = std::thread::spawn({
		let owner = owner.clone();
		move || {
			with_decision_owner(Some(&owner), Some("leader"), || {
				execute_tool(
					"decision_ask",
					&serde_json::json!({
						"question": "which layout?",
						"options": ["grid", "list", "carousel"],
						"timeout_secs": 30
					}),
				)
			})
		}
	});

	// Answer option 2 (1-based) as soon as the question is stored.
	assert!(wait_for_pending(&owner), "decision_ask never stored a decision");
	let decided = decision_api_handle()
		.answer_by_number(2)
		.expect("the user's answer must be accepted");
	assert_eq!(decided.answer, Some(1));

	let text = waiter
		.join()
		.expect("the blocked tool thread must not panic")
		.expect("decision_ask returns Ok once answered");
	assert_eq!(text, "the user chose: \"list\"");

	decision_api_handle().set_listener(None);
	decision_api_handle().set_ui_owner(None);
	decision_api_handle().clear();
}

/// Polls until the owner has a pending decision, so the test does not race the
/// blocked tool thread that is about to store it.
fn wait_for_pending(owner: &str) -> bool {
	for _ in 0..400 {
		if decision_api_handle()
			.list_for(Some(owner))
			.iter()
			.any(|decision| decision.answer.is_none())
		{
			return true;
		}
		std::thread::sleep(std::time::Duration::from_millis(5));
	}
	false
}

/// The `list_subagents` result wording, including the empty install and the
/// placeholders for an agent with no preferred model or provider.
///
/// `render_subagent_list` is exercised directly: `AgentStore::open()` reads
/// `$HOME`, and there is no injectable home for it (`std::env::set_var` is
/// unsafe under edition 2024 and would race other tests). `agents::Agent::new`
/// builds a definition in memory, so the formatting is testable anyway.
#[test]
fn render_subagent_list_names_each_agent_and_its_preferences() {
	assert_eq!(
		render_subagent_list(&[]),
		"No sub-agents installed.",
		"an empty install has to say so, not return a blank line"
	);

	let mut explorer = agents::Agent::new("explorer", "You explore.", "Reads code read-only").unwrap();
	explorer.model = Some("small-1".to_string());
	explorer.provider = Some("cheap".to_string());
	let builder = agents::Agent::new("builder", "You build.", "Implements features").unwrap();

	let rendered = render_subagent_list(&[explorer, builder]);
	assert!(rendered.contains("- explorer — Reads code read-only"), "{rendered}");
	assert!(rendered.contains("model: small-1"), "{rendered}");
	assert!(rendered.contains("provider: cheap"), "{rendered}");
	// No preference means a placeholder, not the word "None" or a missing field.
	assert!(rendered.contains("- builder — Implements features"), "{rendered}");
	assert!(rendered.contains("(model: -, provider: -)"), "{rendered}");
	// The result has to tell the model how to act on it.
	assert!(rendered.contains("subagent"), "{rendered}");
}

/// `list_subagents` accepts an empty argument object and never panics, whatever
/// the ambient `$HOME` holds.
#[test]
fn list_subagents_accepts_no_arguments() {
	let result = execute_tool("list_subagents", &serde_json::json!({}));
	match result {
		Ok(text) => assert!(!text.trim().is_empty(), "list_subagents returned nothing"),
		// An unreadable agent directory is reported, not swallowed.
		Err(error) => assert!(
			error.starts_with("list_subagents:"),
			"the error must name the tool: {error}"
		),
	}
}

/// `list_subagents` is in the spec list with empty parameters, and it is kept
/// away from sub-agents (a child runs a fixed persona and cannot delegate
/// further, so discovery belongs to the leader).
#[test]
fn list_subagents_is_in_the_spec_list_and_excluded_from_subagents() {
	let spec = tools()
		.iter()
		.find(|spec| spec.name == "list_subagents")
		.expect("list_subagents must be registered");
	let parameters = serde_json::json!({
		"type": "object",
		"properties": {},
		"additionalProperties": false
	});
	assert_eq!(spec.parameters, parameters);

	assert!(SUBAGENT_EXCLUDED_TOOLS.contains(&"list_subagents"));
	assert!(!subagent_tools(&["list_subagents"]).contains(&"list_subagents"));
}

/// Background jobs share the process-wide registry, so a test that starts one
/// must not overlap another that starts, polls, or clears: an unrelated
/// `clear_background_session` would otherwise kill a job mid-assertion.
/// Job ids come from one process-wide counter, and these tests run in parallel,
/// so the id is parsed from the result rather than assumed to be `bg1`.
fn id_from_started(started: &str) -> String {
	started
		.split_whitespace()
		.find(|word| word.starts_with("bg") && word.chars().skip(2).all(|c| c.is_ascii_digit()))
		.expect("the started message names the id")
		.to_string()
}

fn background_guard() -> std::sync::MutexGuard<'static, ()> {
	static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
	LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Polls until the job stops running, so a test never depends on how fast the
/// machine is. Returns the last report.
fn poll_until_settled(id: &str) -> String {
	let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
	let mut last = String::new();
	while std::time::Instant::now() < deadline {
		match execute_tool("background_poll", &serde_json::json!({"id": id})) {
			Ok(report) => {
				let settled = report.contains("exited") || report.contains("killed");
				last = report;
				if settled {
					return last;
				}
			}
			Err(error) => panic!("background_poll failed: {error}"),
		}
		std::thread::sleep(std::time::Duration::from_millis(50));
	}
	panic!("job {id} did not settle within 20s; last report: {last}");
}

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
		assert!(LOCAL_TOOLS.contains(&name), "{name} belongs to the repo lane");
		assert!(!WEB_TOOLS.contains(&name), "{name} must not be in the web lane");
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