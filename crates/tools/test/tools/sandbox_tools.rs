use super::*;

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
fn request_access_grants_the_network_without_a_path() {
	let _guard = grant_guard();
	let result = execute_tool("request_access", &serde_json::json!({"network": true}))
		.expect("grant network access");
	assert!(result.contains("network access is granted"), "{result}");
	assert!(sandbox::access_grants().iter().any(|grant| grant.network));

	// A second request is a no-op, not a duplicate entry in the session row.
	execute_tool("request_access", &serde_json::json!({"network": true}))
		.expect("grant network access again");
	assert_eq!(
		sandbox::access_grants()
			.iter()
			.filter(|grant| grant.network)
			.count(),
		1
	);
	sandbox::set_access_grants(Vec::new());
}


/// The network is removed only while no grant opens it. This pins the pairing:
/// a command built with a network grant must not carry `--unshare-net`, or the
/// grant would be accepted, stored, displayed, and still do nothing.
#[cfg(target_os = "linux")]
#[test]
fn a_network_grant_removes_the_network_namespace_flag() {
	let _guard = grant_guard();
	if !sandbox_available() {
		return;
	}
	sandbox::set_access_grants(Vec::new());
	let confined = sandbox::SandboxedCommand::new("sh", &["-c", "true"])
		.expect("build a sandboxed command")
		.into_command();
	assert!(
		confined.get_args().any(|arg| arg == "--unshare-net"),
		"the default sandbox must remove the network"
	);

	sandbox::set_access_grants(vec![permissions::AccessGrant::network()]);
	let open = sandbox::SandboxedCommand::new("sh", &["-c", "true"])
		.expect("build a sandboxed command")
		.into_command();
	assert!(
		!open.get_args().any(|arg| arg == "--unshare-net"),
		"a network grant must keep the network namespace"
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


