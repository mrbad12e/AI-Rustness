use super::*;

/// Whether the opt-in Landlock backend is the one in force.
///
/// The two backends hide a path in different ways — bwrap removes it from the
/// mount namespace, Landlock leaves it visible to `stat` and denies the read —
/// so a probe that only checks existence passes on Landlock while proving
/// nothing. Tests that assert "unreachable" ask this first.
fn landlock_backend() -> bool {
    sandbox::availability()
        .map(|report| report.contains("landlock"))
        .unwrap_or(false)
}

/// Runs `script` and expects the sandbox to refuse it.
fn assert_denied(script: &str, what: &str) {
    if let Ok(output) = sandbox::run_command("sh", &["-c", script]) {
        panic!("{what} must be unreachable inside the sandbox; it returned: {output}");
    }
}

/// Runs `script` and expects the sandbox to allow it.
fn assert_allowed(script: &str, what: &str) -> String {
    sandbox::run_command("sh", &["-c", script])
        .unwrap_or_else(|error| panic!("{what} must work inside the sandbox: {error}"))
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
    let command = format!("echo probe > /tmp/{name} && cat /tmp/{name} && rm -f /tmp/{name}");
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
    if landlock_backend() {
        // No mount mask here: the directory still exists, but every read under
        // the home directory is denied, so there is nothing to list at all.
        assert_denied(&command, "the agents directory");
    } else {
        let listing =
            sandbox::run_command("sh", &["-c", command.as_str()]).expect("list agents dir");
        for secret in ["credential", "config.json", "active.json", "harness.db"] {
            assert!(
                !listing.split_whitespace().any(|entry| entry == secret),
                "{secret} must not be visible inside the sandbox; saw: {listing}"
            );
        }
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
    let command = format!("cat {}/.agents/credential/config.json", home.display());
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

    // The home directory itself must yield nothing: bwrap replaces it with an
    // empty tmpfs, Landlock denies the read.
    let command = format!("ls -A {}", home.display());
    if landlock_backend() {
        assert_denied(&command, "the home directory");
    } else {
        let listing = sandbox::run_command("sh", &["-c", command.as_str()])
            .expect("listing the masked home must still work");
        let entries: Vec<&str> = listing.split_whitespace().collect();
        assert!(
            entries.is_empty() || entries == [".agents"] || entries == [".cargo"],
            "the masked home must not expose the real entries; saw: {listing}"
        );
        for secret in [
            ".ssh",
            ".aws",
            ".gnupg",
            ".config",
            "Documents",
            "Downloads",
        ] {
            assert!(
                !entries.contains(&secret),
                "{secret} must not be visible inside the sandbox; saw: {listing}"
            );
        }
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
    let Some(uid) = std::fs::metadata("/proc/self").ok().map(|meta| meta.uid()) else {
        return;
    };
    let dir = format!("/run/user/{uid}");
    if !Path::new(&dir).is_dir() {
        return;
    }
    if landlock_backend() {
        // The path is neither mounted nor granted, so listing it is denied.
        assert_denied(&format!("ls {dir}"), "the per-user runtime directory");
    } else {
        // `/run` is not mounted into the whitelist root, so it is gone entirely.
        let command = format!("test ! -e {dir}");
        sandbox::run_command("sh", &["-c", command.as_str()])
            .expect("the per-user runtime directory must be absent inside the sandbox");
    }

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
            let path = entry.path().canonicalize().unwrap_or_else(|_| entry.path());
            (path.is_dir() && path != cwd).then_some(path)
        })
    });
    let Some(sibling) = sibling else {
        return;
    };
    if landlock_backend() {
        // Visible to `stat`, unreadable: no rule grants it.
        assert_denied(&format!("ls {}", sibling.display()), "the sibling checkout");
    } else {
        let command = format!("test ! -e {}", sibling.display());
        sandbox::run_command("sh", &["-c", command.as_str()]).unwrap_or_else(|error| {
            panic!(
                "sibling {} must be hidden from a sandboxed command: {error}",
                sibling.display()
            )
        });
    }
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
    if landlock_backend() {
        // Landlock does not create a PID namespace, and it cannot deny a path it
        // has not granted either — so `/proc` is simply not granted and every
        // read under it is refused. `stat` is unmediated, which is why the probe
        // opens the file instead of testing for its existence.
        assert_denied(
            &format!("cat /proc/{pid}/environ"),
            "the harness process environment",
        );
    } else {
        let command = format!("test ! -e /proc/{pid}/environ");
        sandbox::run_command("sh", &["-c", command.as_str()]).unwrap_or_else(|error| {
            panic!("the harness PID {pid} must not be visible through /proc: {error}")
        });
    }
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
    if landlock_backend() {
        // There is no argv flag to inspect: the network is a rule in the ruleset,
        // pinned behaviourally by `a_landlock_backend_denies_the_network`.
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
    assert_eq!(
        ordered[0].path,
        dir.canonicalize().unwrap().to_string_lossy()
    );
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

    if sandbox::SandboxedCommand::new("true", &[] as &[&str]).is_err() {
        // No sandbox helper: `new` fails closed, so there is nothing to test.
        let _ = fs::remove_dir_all(&dir);
        return;
    }

    let command = format!("echo probe > {}/probe.txt", dir.display());
    assert!(
        sandbox::run_command("sh", &["-c", command.as_str()]).is_err(),
        "an ungranted directory must stay read-only"
    );

    sandbox::set_access_grants(vec![permissions::AccessGrant::write(dir.to_string_lossy())]);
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

/// Whether a program the sandbox can see exists on this host.
#[cfg(target_os = "linux")]
fn has_program(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .any(|candidate| candidate.is_file())
        })
        .unwrap_or(false)
}

/// The ceilings are applied by `prlimit` *before* `bwrap`, so everything the
/// command starts inherits them and cannot raise them; and a dimension set to
/// `0` emits no flag at all, which is the whole difference between a limit and a
/// comment.
#[cfg(target_os = "linux")]
#[test]
fn resource_limits_wrap_bwrap_in_prlimit() {
    let _guard = grant_guard();
    if !sandbox_available() {
        return;
    }
    let limits = sandbox::ResourceLimits {
        address_space_bytes: 64 * 1024 * 1024,
        cpu_seconds: 0,
        processes: 30,
    };
    let command = sandbox::SandboxedCommand::new_with_limits("true", &[] as &[&str], limits)
        .expect("build a limited command")
        .into_command();
    assert_eq!(
        command.get_program().to_string_lossy().rsplit('/').next(),
        Some("prlimit"),
        "a limit must be applied by prlimit, before bwrap"
    );
    let args: Vec<String> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();
    assert!(args.iter().any(|arg| arg == "--as=67108864"), "{args:?}");
    assert!(args.iter().any(|arg| arg == "--nproc=30"), "{args:?}");
    assert!(
        !args.iter().any(|arg| arg.starts_with("--cpu=")),
        "a disabled dimension must not emit a flag: {args:?}"
    );
    // `prlimit` must exec the sandbox wrapper (same PID, same process group), and
    // the command's argv must still follow it. Under Landlock the wrapper *is* the
    // command; under bwrap it is the bwrap binary.
    let expected = if landlock_backend() { "true" } else { "bwrap" };
    let separator = args
        .iter()
        .position(|arg| arg == "--")
        .expect("prlimit separates its flags from the program");
    assert!(
        args[separator + 1].ends_with(expected),
        "prlimit must exec {expected}: {args:?}"
    );

    // With every dimension disabled the argv is the old one: no wrapper.
    let plain = sandbox::SandboxedCommand::new_with_limits(
        "true",
        &[] as &[&str],
        sandbox::ResourceLimits::none(),
    )
    .expect("build an unlimited command")
    .into_command();
    assert_ne!(
        plain.get_program().to_string_lossy().rsplit('/').next(),
        Some("prlimit"),
        "no configured limit must not add a wrapper"
    );
}

/// The environment knobs: memory on by default, CPU and processes off, `0`
/// disables a dimension, and a typo keeps the default instead of silently
/// removing the ceiling.
#[test]
fn resource_limit_settings_default_and_parse() {
    let default = sandbox::ResourceLimits::default();
    assert_eq!(default.address_space_bytes, 8 * 1024 * 1024 * 1024);
    assert_eq!(default.cpu_seconds, 0);
    assert_eq!(default.processes, 0);
    assert!(!default.is_empty());
    assert!(
        default.describe().contains("8192 MiB"),
        "{}",
        default.describe()
    );

    let parsed = sandbox::ResourceLimits::from_values(Some("64"), Some("0"), Some("256"));
    assert_eq!(parsed.address_space_bytes, 64 * 1024 * 1024);
    assert_eq!(parsed.cpu_seconds, 0);
    assert_eq!(parsed.processes, 256);

    let typo = sandbox::ResourceLimits::from_values(Some("lots"), Some(""), Some("many"));
    assert_eq!(
        typo, default,
        "an unparseable value must keep the default, not drop the ceiling"
    );

    assert!(sandbox::ResourceLimits::none().is_empty());
    assert_eq!(
        sandbox::ResourceLimits::none().describe(),
        "no memory limit, no CPU limit, no process limit"
    );
}

/// The memory ceiling must actually bind, and its failure must not look like a
/// timeout — `timeout_secs` cannot help a command that was killed by `RLIMIT_AS`.
#[cfg(target_os = "linux")]
#[test]
fn a_memory_limit_stops_a_runaway_allocation_without_reporting_a_timeout() {
    let _guard = grant_guard();
    if !sandbox_available() {
        return;
    }
    let probe: (&str, Vec<&str>) = if has_program("perl") {
        ("perl", vec!["-e", "$x = \"x\" x (300 * 1024 * 1024)"])
    } else if has_program("python3") {
        ("python3", vec!["-c", "x = b'x' * (300 * 1024 * 1024)"])
    } else {
        // No allocator to probe with; skip rather than pretend.
        return;
    };
    let limits = sandbox::ResourceLimits {
        address_space_bytes: 64 * 1024 * 1024,
        ..sandbox::ResourceLimits::none()
    };
    let error = sandbox::SandboxedCommand::new_with_limits(probe.0, &probe.1, limits)
        .expect("build a limited command")
        .with_timeout(std::time::Duration::from_secs(60))
        .run()
        .expect_err("300 MiB under a 64 MiB ceiling must fail");
    assert_ne!(
        error.kind(),
        std::io::ErrorKind::TimedOut,
        "a resource kill must not be reported as a timeout: {error}"
    );

    // The same command without the ceiling succeeds, so the failure above is the
    // limit and not the sandbox refusing the interpreter.
    sandbox::SandboxedCommand::new_with_limits(probe.0, &probe.1, sandbox::ResourceLimits::none())
        .expect("build an unlimited command")
        .with_timeout(std::time::Duration::from_secs(60))
        .run()
        .expect("the same allocation must succeed without the ceiling");
}

/// `/doctor` reads this: the backend that `new` would really use, plus the
/// ceilings in force. A check that cannot see the limits cannot be trusted with
/// them.
#[cfg(target_os = "linux")]
#[test]
fn availability_names_the_backend_and_the_effective_limits() {
    if !sandbox_available() {
        return;
    }
    let report = sandbox::availability().expect("a sandboxed host reports its backend");
    assert!(
        report.contains("bubblewrap") || report.contains("landlock"),
        "{report}"
    );
    assert!(
        report.contains("address space") || report.contains("no resource limits"),
        "the report must state the limits in force: {report}"
    );
    if landlock_backend() {
        assert!(report.contains("landlock (ABI "), "{report}");
        assert!(report.contains("network denied"), "{report}");
    } else {
        assert!(report.contains("bubblewrap"), "{report}");
    }
}
/// `auto` never picks Landlock, and an explicit request is never silently
/// ignored: those two rules are what keep this switch from widening a sandbox
/// or lying about it.
#[cfg(target_os = "linux")]
#[test]
fn backend_selection_prefers_bwrap_and_never_falls_back_silently() {
    use sandbox::Backend;
    let bwrap = Some(PathBuf::from("/usr/bin/bwrap"));

    // Auto prefers bwrap even where Landlock is available.
    assert!(matches!(
        sandbox::resolve_backend(None, bwrap.clone(), Some(6)).expect("auto"),
        Backend::Bwrap(_)
    ));
    // A missing bwrap is an error, never a quiet switch to Landlock — and the
    // message names both remedies.
    let error = sandbox::resolve_backend(None, None, Some(6)).expect_err("no bwrap");
    let message = error.to_string();
    assert!(message.contains("bubblewrap"), "{message}");
    assert!(
        message.contains("HARNESS_SANDBOX_BACKEND=landlock"),
        "{message}"
    );
    // An explicit request wins over an installed bwrap, so the backend can be
    // exercised on a host that has both.
    assert!(matches!(
        sandbox::resolve_backend(Some("landlock"), bwrap.clone(), Some(6)).expect("landlock"),
        Backend::Landlock { abi: 6 }
    ));
    // ABI 3 cannot deny the network, so it is refused rather than narrowed.
    let old = sandbox::resolve_backend(Some("landlock"), None, Some(3)).expect_err("abi 3");
    assert!(old.to_string().contains("ABI 3"), "{old}");
    // A kernel without Landlock.
    let absent = sandbox::resolve_backend(Some("landlock"), None, None).expect_err("no landlock");
    assert!(absent.to_string().contains("provide Landlock"), "{absent}");
    // A typo names the accepted values instead of falling back to auto.
    let typo = sandbox::resolve_backend(Some("landLock"), bwrap, Some(6)).expect_err("typo");
    assert!(
        typo.to_string()
            .contains("use 'auto', 'bwrap' or 'landlock'"),
        "{typo}"
    );
}

/// Landlock's own contract: the system tree stays readable, the project and
/// `/tmp` stay writable, and the network is denied by a rule rather than by a
/// namespace. Skips unless the opt-in backend is in force.
#[cfg(target_os = "linux")]
#[test]
fn a_landlock_backend_reads_the_system_tree_and_denies_the_network() {
    let _guard = grant_guard();
    if !sandbox_available() || !landlock_backend() {
        return;
    }
    // The backend is not meant to hide the system tree.
    let passwd = assert_allowed("head -1 /etc/passwd", "reading /etc/passwd");
    assert!(passwd.contains(':'), "{passwd}");

    // A procfs read is denied on purpose: granting `/proc` would hand back
    // `/proc/<harness-pid>/environ`, the leak `--unshare-pid` closes.
    assert_denied("cat /proc/self/status", "reading /proc");

    // Writes outside the project, `/tmp` and a grant are refused.
    let outside = format!("/var/tmp/my-rust-harness-landlock-{}", process::id());
    assert_denied(
        &format!("printf x > {outside}"),
        "a write outside the writable roots",
    );

    if !has_program("python3") {
        return;
    }
    // A TCP connection is refused by the ruleset, not by the network being down.
    let probe = "import socket\n\
	             s = socket.socket()\n\
	             s.settimeout(1)\n\
	             try:\n\
	             \x20   s.connect((\"127.0.0.1\", 9))\n\
	             except PermissionError:\n\
	             \x20   print(\"denied\")\n\
	             except OSError:\n\
	             \x20   print(\"reached\")\n";
    let script = format!("python3 -c '{probe}'");
    let output = assert_allowed(&script, "the network probe");
    assert_eq!(
        output.trim(),
        "denied",
        "the network must be denied: {output}"
    );

    // The same switch bwrap reads (`--unshare-net`) also turns the network rules
    // off, so a grant cannot be accepted, stored, and still do nothing.
    sandbox::set_access_grants(vec![permissions::AccessGrant::network()]);
    let with_grant = sandbox::run_command("sh", &["-c", script.as_str()]);
    sandbox::set_access_grants(Vec::new());
    let with_grant = with_grant
        .unwrap_or_else(|error| panic!("a network grant must not break the command: {error}"));
    assert_ne!(
        with_grant.trim(),
        "denied",
        "a network grant must allow a connection: {with_grant}"
    );
}
