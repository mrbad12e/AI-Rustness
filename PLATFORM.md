# PLATFORM.md — extending the sandbox backends

A step-by-step guide to the three items under **Platform and sandbox** in
[`NOT-IMPLEMENTED.md`](NOT-IMPLEMENTED.md):

1. [Make Windows fail closed](#task-0-do-this-first-make-windows-fail-closed) (**S**) — **shipped**
2. [Sandbox resource limits](#task-1-sandbox-resource-limits) (**M**) — **shipped**
3. [A Landlock fallback on Linux](#task-2-a-landlock-fallback-on-linux) (**L**) — **shipped (opt-in)**
4. [A Windows sandbox backend](#task-3-a-windows-sandbox-backend) (**L**) — **shipped (native, untested at runtime here)**

Read [`docs/sandbox.md`](docs/sandbox.md) first — what the sandbox is *today* and
why each mount exists. This page is only about changing the backend. The code is
`crates/tools/src/sandbox.rs` (tabs, like every file in `crates/tools/src`).

Do them in the order listed. Task 0 is a correctness bug that should not wait for
a design; Task 1 is testable on any Linux box; Task 2 depends on whether the
`landlock` crate is available offline; Task 3 is a new backend and needs a
Windows machine or CI to verify anything at all.

---

## The one rule

**Every backend must either confine the command or refuse it. There is no
unsandboxed fallback.**

`SandboxedCommand::new` is the only constructor for a model-authored command, and
`bash` and `background_exec` both go through it. That is why the module has no
`Command::new(command)` path for a missing `bwrap`: a fallback would hand an
allow-listed interpreter the real `$HOME`, the network and every inherited
secret, silently. See the "Deliberate non-goals" section of
`NOT-IMPLEMENTED.md`.

A new backend joins by satisfying this contract:

| Property | Requirement |
| --- | --- |
| No backend available | `new` returns `Err`; the tool reports it and nothing runs |
| An unconfined command | not representable: `SandboxedCommand` is only built by a backend |
| `run` / `run_output` / `spawn_output` | unchanged signatures and behaviour |
| stdin | `/dev/null`; a tool never consumes the harness's terminal |
| timeout | `self.timeout` kills the process group, then reports both tails |
| streams | reader threads, `DRAIN_GRACE` after exit, never `Command::output()` |
| environment | `apply_sandbox_env`'s allowlist, not an inherited environment |
| grants | `ordered_grants` applied; deepest path last so it wins |
| home | no `$HOME` secrets visible, whether by masking or denying |
| `/doctor` | `tools::sandbox::availability()` names the backend actually used |

The last row is load-bearing: `/doctor` calls `availability()`, and it must be the
*same* predicate `new` uses. A green line that promises a shell the next `bash`
call refuses is worse than no check.

---

## Task 0 (do this first): make Windows fail closed

**Size:** S — an afternoon including the docs. **Status: shipped.** The fallback
is now a `#[cfg(not(any(target_os = "linux", target_os = "macos")))]` refusal
that returns `io::ErrorKind::Unsupported`, the `sandboxed` field and
`is_sandboxed()` are gone (a value of the type is now always a confined command),
and `availability()` and `new` share the one `PLATFORM_UNSUPPORTED` sentence. The
steps below are kept as the record of *why*, not as work to do.

### The bug

`SandboxedCommand::new` has three branches:

* `#[cfg(target_os = "linux")]` — builds `bwrap`, **returns** `Ok`.
* `#[cfg(target_os = "macos")]` — builds `sandbox-exec`, **returns** `Ok`.
* the final block (`#[allow(unreachable_code)]`) — a plain `Command::new(command)`
  with `sandboxed: false`.

On Linux and macOS the first two branches return, so the final block is
unreachable. **On Windows neither branch exists, so the final block is the
implemented backend**: `bash` runs with no sandbox at all, while
`NOT-IMPLEMENTED.md` and `AGENTS.md` say Windows is unsupported. That is the
silent widening the module's own comments forbid.

### Steps

1. Read `SandboxedCommand::new` in `crates/tools/src/sandbox.rs` (the Linux
   branch starts around the `find_bwrap` call; the fallback is the last block
   before `run`).
2. Replace that fallback with a refusal on every other platform:

   ```rust
   #[cfg(not(any(target_os = "linux", target_os = "macos")))]
   {
       let _ = (command, &args);
       return Err(io::Error::new(
           io::ErrorKind::Unsupported,
           "sandbox unavailable: this platform has no sandbox backend, so the \
            command was not run; use Linux (bubblewrap) or macOS (sandbox-exec)",
       ));
   }
   ```

   Keep the `process_group(0)` setup inside the Linux/macOS backends; the
   refusal needs no child.
3. Delete the now-dead `sandboxed: false` construction. If a field or method
   stops being reachable, remove it rather than leaving a way back.
4. `tools::sandbox::availability()` already returns `Err` on other platforms;
   make its wording match the constructor's.
5. Update [`docs/sandbox.md`](docs/sandbox.md) (the "missing bwrap is fatal"
   paragraph) and the `AGENTS.md` sandbox bullet to say the same thing.
6. Build and test:

   ```bash
   cargo build
   cargo test -p tools
   ```

   The existing sandbox tests already skip when the host has no backend
   (`sandbox_available()` in `crates/tools/test/tools/mod.rs`), so nothing on
   Linux changes. You cannot compile the Windows branch here; the CI matrix in
   Task 3 is what proves it.

### Acceptance

* `SandboxedCommand::new` cannot produce an unsandboxed command on any target.
* `grep -n "sandboxed: false" crates/tools/src/sandbox.rs` finds nothing.
* The error names the supported platforms, not a raw `ENOSYS`.

---

## Task 1: sandbox resource limits

**Size:** M — a day or two with tests. **Status: shipped**, with one deliberate
deviation from the plan below: the ceilings are passed to
`SandboxedCommand::new_with_limits` rather than mutated through the environment
in tests, because the grant registry and every other sandboxed command run in
parallel. `ResourceLimits::from_values` is the pure parser the env path uses.
The steps below are kept as the record of *why*.

### What is bounded today

Only time and job count:

* `COMMAND_TIMEOUT` = 300 s per `bash` call, `MAX_COMMAND_TIMEOUT` = 3600 s when
  the model passes `timeout_secs`;
* background jobs: `MAX_BACKGROUND_JOBS` = 4 and `BACKGROUND_TTL` = 45 min;
* nothing else. `bwrap` sets **no memory, CPU-time or process ceiling**, so one
  command — a runaway `cargo build`, a JS build, a `yes | head` mistake — can
  consume the host's memory or fork-bomb the user's account. The docs already say
  so; this task makes it untrue.

### Where a limit belongs

Wall-clock time is already handled. The missing dimensions are:

| Limit | Mechanism | Inherited by children? |
| --- | --- | --- |
| address space / data | `RLIMIT_AS` / `RLIMIT_DATA` | yes |
| CPU seconds | `RLIMIT_CPU` | yes |
| processes | `RLIMIT_NPROC` | yes |
| all of the above + accounting | cgroup v2 | yes, but needs delegation |

`RLIMIT_*` limits are inherited across `exec`, so setting them on the process
that becomes `bwrap` covers everything the command starts. That is the important
property: the limit must not be something the command can raise.

### Recommended first implementation: `prlimit` before `bwrap`

`prlimit` is util-linux; this machine has it at `/usr/bin/prlimit`, and the
module already shells out to `kill` for process-group termination, so an external
util is not a new kind of dependency. `prlimit` execs the next program, so the
PID, process group and `--die-with-parent` relationship are unchanged.

1. Add the resolution and the policy near `find_bwrap`:

   ```rust
   /// Ceilings applied to every sandboxed command. `0` disables a dimension.
   #[derive(Debug, Clone, Copy)]
   pub struct ResourceLimits {
       pub address_space_bytes: u64,
       pub cpu_seconds: u64,
       pub processes: u64,
   }
   ```

   Defaults: **memory on**, CPU and processes **off**. Reasons, in the order they
   will bite:

   * `RLIMIT_AS` is virtual address space. The JVM, Go's runtime and some
     allocators reserve far more than they touch, so pick a generous ceiling
     (for example 8 GiB) and let the user lower it. A 512 MiB default would break
     ordinary builds and be blamed on the sandbox.
   * `RLIMIT_CPU` counts CPU *seconds across threads*, so it is not wall time. A
     16-core build burns it 16× faster than a single-threaded one; a low default
     kills legitimate work. Leave it off unless the user asks.
   * `RLIMIT_NPROC` is counted **per uid**, not per process group, and the user's
     other processes count against it. A value low enough to stop a fork bomb can
     also stop the desktop session from starting the next app. Ship it opt-in.

   Read the values from `HARNESS_SANDBOX_MEMORY_MB`,
   `HARNESS_SANDBOX_CPU_SECS`, `HARNESS_SANDBOX_MAX_PROCS`; `0` means "no
   limit". Document them in `docs/sandbox.md`.

2. In the Linux branch, build the argv before constructing `Command`:

   ```
   prlimit --as=<bytes> --cpu=<secs> --nproc=<n> -- bwrap <existing args>
   ```

   Only include a flag whose limit is non-zero. If a limit is requested and
   `prlimit` is not installed, **return an error** rather than ignoring it: the
   user asked for a ceiling and silently dropping it is the same failure as a
   silent sandbox fallback. (`find_in_path` already exists for macOS; make it
   shared or add a Linux twin instead of duplicating the PATH walk.)
3. Report the effective values. Add them to the probe (`SandboxedCommand` field,
   or a `limits()` accessor) and print them from `tools::sandbox::availability()`
   so `/doctor` shows them. A limit nobody can see is a limit nobody will trust.
4. Tests in `crates/tools/test/tools/sandbox_tools.rs`, each taking
   `grant_guard()` and returning early when `!sandbox_available()`:

   * **Construction:** a probe reports the configured limits, and a limit of `0`
     omits its flag.
   * **Enforcement:** run a small allocator under a low test limit (for example
     `HARNESS_SANDBOX_MEMORY_MB=64` by temporarily setting the variable, or a
     constructor parameter — do not mutate process-global env in parallel tests
     without `grant_guard`). A portable probe is `perl`/`python3` if present:

     ```sh
     perl -e '$x = "x" x (300 * 1024 * 1024)'
     ```

     Assert the command **fails**, and that the harness is still alive. Skip when
     neither interpreter exists rather than pretending to test it.
   * **Not a timeout:** a memory-killed command must not be reported as "timed
     out"; the error should name the resource or the signal.
5. Update `docs/sandbox.md` and `AGENTS.md`.

### macOS note

`sandbox-exec` has no `prlimit`; `RLIMIT_AS` is not reliably enforced there
(`RLIMIT_DATA` is closer). Either implement limits in the macOS branch with a
`pre_exec` + `setrlimit` (requires `libc`, and `pre_exec` is `unsafe`) or say
plainly in the docs that limits are Linux-only for now. Do not claim a limit
that the platform ignores.

### Acceptance

* `HARNESS_SANDBOX_MEMORY_MB=64 bash` cannot allocate 300 MiB.
* The same command without the variable succeeds.
* `/doctor` prints the effective limits.
* `cargo test -p tools` passes on a host with and without `bwrap` (skips).

---

## Task 2: a Landlock fallback on Linux

**Size:** L — a week or more, and the design decision is larger than the code.
**Status: shipped as an opt-in backend.** Deviations from the plan below, all
written into `docs/sandbox.md`:

- The crate resolves (`landlock` 0.4.8) and the kernel here reports ABI 6. The
  crate hides the ABI number by design, so `sandbox.rs` makes the one raw
  `landlock_create_ruleset(NULL, 0, VERSION)` call for the report and the
  network gate; `libc` is a Linux-only dependency for it.
- `Backend` is exactly the enum below, and `choose_backend` (pure:
  `resolve_backend`) is the one predicate `availability()` and `new` share.
- `HARNESS_SANDBOX_BACKEND=landlock` **wins over an installed bwrap**, so the
  switch can be tried on a host that has both. `auto` still never picks it.
- ABI < 4 is refused rather than shipped without the network rule.
- The ruleset is built in the parent (only syscalls run in `pre_exec`, and a
  `restrict_self` that is not `FullyEnforced` aborts the exec).
- `/proc` is not granted at all, so the harness `/proc/<pid>/environ` is
  unreadable; `/tmp/.X11-unix` stays reachable and is documented as a narrower
  boundary rather than hidden here.
- No wrapper is needed for `RLIMIT_*`: `prlimit` execs the command itself, so
  Task 1's ceilings apply unchanged.

The steps below are kept as the record of *why*.

### What Landlock can and cannot replace

Landlock is an unprivileged LSM. A process restricts *itself* (after
`PR_SET_NO_NEW_PRIVS`), and every child inherits the restriction. Rules are
path-hierarchy based, and newer ABIs add network rules (networking since ABI 4,
Linux 6.7).

It replaces **file access control**, not the whole sandbox:

| bwrap gives | Landlock gives |
| --- | --- |
| whitelist *mount namespace* — paths are absent | deny rules — paths still exist, access is `EACCES` |
| `--unshare-net` (always) | network deny only on ABI ≥ 4 |
| `--unshare-pid` — `/proc` shows only the sandbox | **no PID namespace**; `/proc` must be handled explicitly |
| `--die-with-parent` | no; the parent-death relationship is the harness's own |
| writable `/tmp`, read-only system tree | same shape via rules, but "read-only" means "deny writes", not "bind read-only" |
| grants as bind mounts | rules; a path outside every rule is inaccessible |

The `/proc` row is the trap. If a command may read `/proc` (many tools do), it can
read `/proc/<harness-pid>/environ` under the same uid — the environment clearing
protects the child's own env, not the harness's file. bwrap closes that with a new
PID namespace. Landlock alone does not. Treat a Landlock backend as *narrower*
than bwrap and either combine it with user namespaces (`unshare -Urmp`, if the
host permits unprivileged user namespaces) or document the reduction before
shipping.

**Recommendation:** land it as an explicit opt-in
(`HARNESS_SANDBOX_BACKEND=landlock`), not as an automatic replacement for bwrap,
until it matches the PID and network properties. "bwrap is missing" must keep
failing closed by default.

### Step 1 — check the dependency offline

The offline registry is not the index:

```bash
# after editing Cargo.toml, not before
cargo build --offline
```

Edit `crates/tools/Cargo.toml` by hand to add the crate (this repository's
`HANDOFF.md` records that `cargo add --offline` reads the index, not the cached
sources). Check `landlock`'s version against the kernel ABI the crate reports.
If it does not resolve, stop and choose a different design (vendoring is a
separate decision) rather than hand-rolling raw syscalls.

### Step 2 — one backend enum, chosen once

Right now `new` is two `cfg` blocks that each construct and return. Replace that
with a resolver so the choice is visible and `/doctor` can report it:

```rust
enum Backend {
    Bwrap(PathBuf),
    SandboxExec(PathBuf),
    Landlock { abi: u32 },
}

fn choose_backend() -> Result<Backend, String> { ... }
```

Rules for `choose_backend`:

* bwrap present → `Bwrap`, unchanged.
* else Landlock supported **and explicitly enabled** → `Landlock`.
* else → the current error, naming both remedies.
* Never pick Landlock silently just because bwrap is absent.

`availability()` returns the same enum's label, and both go through one predicate
so `/doctor` cannot disagree with `new`.

### Step 3 — build the rules

Landlock handles filesystem access as a set of handled access bits and rules on
path hierarchies. In outline (the crate's API names depend on the version you
resolve, so read its docs for the exact builder):

1. Handled filesystem access = everything the crate's `AccessFs::from_all(abi)`
   supports (read/write/execute/remove/make/`REFER`/`TRUNCATE` as the ABI allows).
2. Read-only for `/usr`, `/etc`, `/opt`, `/sys`, `/proc` (see the `/proc` warning
   above), the skills directory, `CARGO_HOME`, `RUSTUP_HOME`.
3. Read + write for the project directory and `/tmp`.
4. `ordered_grants(&access_grants())` → read for every grant, plus write for
   `grant.write`, applied deepest-last so a narrow read-only hole wins.
5. Deny-by-default: a path outside every rule is not accessible. That is the
   whitelist semantics the module already has.
6. Network: if `abi >= 4`, add a ruleset with no network access. If
   `abi < 4`, the backend **cannot** confine the network; refuse to call it a
   sandbox, or keep bwrap mandatory for that host.

The home mask becomes "no rule grants `$HOME`", which means `$HOME/.ssh` is
denied rather than absent. `masked_home()` and `masked_runtime()` currently mean
"removed from the namespace"; either keep reporting them with the new wording or
rename the methods. Do not leave a comment claiming they are masked.

### Step 4 — apply before `exec`, and fail closed

Landlock must be applied in the child between `fork` and `exec`, or the first
commands make syscalls in the harness's own unrestricted process. Use
`std::os::unix::process::CommandExt::pre_exec`:

```rust
unsafe {
    cmd.pre_exec(move || {
        // async-signal-safe only: build/apply the ruleset here, or apply a
        // pre-built one. Nothing that allocates after fork if it can be avoided.
        restrict(&ruleset).map_err(|error| io::Error::new(io::ErrorKind::Other, error))
    });
}
```

A `pre_exec` error aborts the exec: the command never runs unrestricted. That is
the fail-closed property. Test it by injecting a failing ruleset in a unit test,
not by relying on the happy path.

`PR_SET_NO_NEW_PRIVS` is required for unprivileged Landlock; the crate's
`restrict_self` normally sets it. If you hand-roll, set it before restricting.

### Step 5 — process lifecycle

Without a PID namespace, the existing lifecycle still works:

* `process_group(0)` in `new` on the command, so `kill_process_group` reaches the
  tree;
* `kill -KILL -<pid>` in `kill_process_group` (already present);
* the timeout loop and `DRAIN_GRACE` are unchanged;
* background jobs inherit the same argv, so `spawn_output` is unchanged.

What is lost: `--die-with-parent`. The harness's own exit path (`--die-with-parent`
in bwrap) does not exist here, so a Landlock child could outlive the harness if
the harness is killed with `SIGKILL`. Note it; a later cgroup/`prctl` parent-death
step can close it.

### Step 6 — tests

Put them in `crates/tools/test/tools/sandbox_tools.rs`, gated and honest:

```rust
fn landlock_available() -> bool {
    // A probe that creates and restricts a ruleset once, not a file check.
}
```

* `$HOME/.ssh` read fails inside the sandbox (skip if absent).
* A write outside the project and `/tmp` fails.
* A write inside the project succeeds.
* A read of `/etc/passwd` succeeds (the backend is not meant to hide the system
  tree).
* Network: denied only when `abi >= 4`; otherwise assert that `/doctor` says the
  network is not confined (do not assert a property the kernel does not provide).
* A sibling checkout is not readable if it was not granted.

Skip by returning early when the probe fails, the way `sandbox_available()`
already does; "this kernel/config does not support it" is an environment fact,
not a passing test.

### Acceptance

On a host with Landlock and no `bwrap`, with
`HARNESS_SANDBOX_BACKEND=landlock`:

* `bash` runs and can read the project and `/tmp`;
* writing to `$HOME` fails;
* `/doctor` names `landlock (ABI n)` and states whether the network is confined;
* without the opt-in, a missing bwrap still refuses to run.

---

## Task 3: a Windows sandbox backend

**Size:** L — a new backend, plus a CI matrix. Start only after Task 0 shipped.
**Status: shipped as the native AppContainer + Job Object backend.** The code is
`crates/tools/src/sandbox/windows.rs`; the plan below is kept as the record of
*why*. Deviations from it:

- ACLs are applied with `icacls` rather than `SetNamedSecurityInfoW` — the
  explicitly permitted first implementation. The ACEs persist on the granted
  directories, and the stable profile name reuses them.
- `CreateProcessW` is called directly (with `CREATE_SUSPENDED`, then the job
  assignment, then `ResumeThread`). `CommandExt::raw_attribute` is still
  unstable, so `std::process::Command` cannot carry the security-capabilities
  attribute, as this page warned.
- The resource ceilings reuse `HARNESS_SANDBOX_*`: memory maps to
  `JOB_OBJECT_LIMIT_PROCESS_MEMORY`/`JOB_MEMORY`, processes to
  `ACTIVE_PROCESS`, CPU seconds to `JOB_OBJECT_LIMIT_JOB_TIME`.
- `sandbox/windows.rs` is a submodule, and `ChildProcess` in `sandbox.rs`
  abstracts the raw-handle child so `run`/`run_output`/`spawn_output` keep their
  signatures.

**Not done:** Phase 4 (a `windows-latest` CI job). Nothing here was executed on
Windows; the Windows branch was only typechecked against
`x86_64-pc-windows-gnu`. The smoke assertions in Phase 4 are still the check
that matters.

Task 0 makes Windows honest (refuse). Now make it usable, in phases. Each phase
can ship on its own.

### Phase 1 — decide the confinement model

| Option | Confinement | Effort | Honest label |
| --- | --- | --- | --- |
| WSL2 + the Linux backend | bwrap inside the distro | M | `wsl:bwrap` |
| Job Object + restricted token | resource/privilege limits | M | not a filesystem boundary |
| AppContainer + Job Object | token, filesystem ACLs, network capabilities | L | native sandbox |

Pick one before writing code. The rest of this section assumes **AppContainer +
Job Object**, because it is the only one that gives the property the module
promises: the child cannot read the user's home directory or reach the network
except where granted. WSL2 is a reasonable shortcut if the target users already
have it; document the path translation and the fact that `wsl.exe` termination
does not reliably kill a process tree.

### Phase 2 — the native plumbing

`windows-sys` is the dependency to check offline (same `cargo build --offline`
step). Add it only under `[target.'cfg(windows)'.dependencies]`.

1. **AppContainer SID.** Create a profile once with
   `CreateAppContainerProfile` (or derive an existing one with
   `DeriveAppContainerSidFromAppContainerName`). A stable name such as
   `my-rust-harness-sandbox` means one profile, not one per command.
2. **Filesystem grants.** An AppContainer has no access to the user's files by
   default. Grant the project directory (read/write), the temp directory, and any
   `AccessGrant` to the profile SID with `SetNamedSecurityInfoW` (or an `icacls`
   call as a first, clearly-labelled implementation). This is the hardest part;
   budget most of the time here.
3. **Environment.** Windows needs a different allowlist than `SANDBOX_ENV`:
   `SystemRoot`, `ComSpec`, `PATHEXT`, `TEMP`, `TMP`, `USERPROFILE` (masked by
   the ACLs), plus `PATH`, `LANG`/`LC_*`. Without `SystemRoot`/`ComSpec` even
   `cmd.exe` fails. Add a `#[cfg(windows)]` allowlist rather than widening the
   shared one.
4. **Spawn with the capability.** `std::process::Command` cannot attach a token
   or a security-capabilities attribute, so this branch cannot use it. Call
   `CreateProcessW` with `EXTENDED_STARTUPINFO_PRESENT` and a
   `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES` attribute initialized from the
   AppContainer SID; start `CREATE_SUSPENDED`, assign to the Job Object, then
   `ResumeThread`.
5. **Pipes.** Create the stdout/stderr pipes with `CreatePipe`, make the read ends
   non-inheritable, put the write ends in `STARTUPINFO`, and reuse the existing
   reader-thread + `DRAIN_GRACE` design. Keep the same `io::Result<Output>`
   contract so `run`/`run_output` do not change.
6. **Job Object.** `CreateJobObjectW`; set
   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (the `--die-with-parent` equivalent),
   `JOB_OBJECT_LIMIT_ACTIVE_PROCESS` (the process ceiling), and
   `JOB_OBJECT_LIMIT_PROCESS_MEMORY`/`JOB_OBJECT_LIMIT_JOB_MEMORY` (Task 1's
   limits, in Windows terms). On timeout, `TerminateJobObject` — that is the
   process-tree kill, so `kill_process_group` needs a cfg branch.
7. **Network.** An AppContainer profile without the `internetClient` capability
   cannot open a socket. That is the `--unshare-net` equivalent; add the
   capability only for an explicit future network grant.

### Phase 3 — wire it into the module

* `#[cfg(windows)]` branch of `new` returns the AppContainer command wrapper, so
  `is_sandboxed()` is true.
* `availability()` returns `"appcontainer (profile my-rust-harness-sandbox)"`.
* The refusal from Task 0 stays for targets with no backend (for example a
  Windows build where the profile cannot be created — fail closed, do not fall
  back to `Command::new`).
* `bash` on Windows runs `cmd.exe /C` or PowerShell, not `sh`; that decision
  belongs in `crates/tools/src/bash.rs` (or wherever `bash` builds the command)
  and must be made before the sandbox wrapper, so the wrapper is not
  command-specific. Gate the tests and the tool description on the platform.

### Phase 4 — CI

Nothing here can be verified on Linux. Add a `windows-latest` job that at least:

* runs `cargo test -p tools` (the sandbox tests skip when the profile cannot be
  created);
* runs a smoke script that asserts `bash` can read the project, cannot read
  `%USERPROFILE%\.ssh`, and cannot open a socket.

If the native path is not ready, ship Phase 0 + a `windows` job that asserts the
**refusal** — that is already a meaningful guarantee.

### Acceptance

* `bash` works in a Windows checkout and cannot read `%USERPROFILE%` outside the
  project.
* A timeout kills the whole job object (no orphaned `cmd.exe`).
* `/doctor` names `appcontainer`, and the refusal is unreachable on a configured
  host.
* CI proves the read and network denials, not just that the command exits 0.

---

## Verification for every task

```bash
cargo build
cargo test -p tools
cargo test                      # the fixture suites need building too, but this is the
                                # offline baseline
```

Then, with a throwaway database so no real session is touched:

```bash
MY_RUST_HARNESS_DB=/tmp/opencode/p.db ./target/debug/my-rust-harness --prompt "/doctor"
```

The REPL prints the report; the TUI shows it as one replacing block. A backend
change is not done until `/doctor` names the new backend and a real `bash` call
demonstrates the property the check claims.

## The traps, collected

* **Do not add a fallback to an unsandboxed `Command`.** That is the failure the
  module exists to prevent; Task 0 removes the one silent path that already
  existed.
* **`cargo add --offline` lies.** It reads the registry index while
  `cargo build --offline` resolves from cached sources. Edit `Cargo.toml`.
* **`availability()` and `new` must agree.** `/doctor` reuses the former; a
  separate predicate drifts and lies.
* **`RLIMIT_AS` is virtual memory.** A default small enough to stop a leak breaks
  the JVM and some allocators; make the ceiling generous and the knob visible.
* **`RLIMIT_CPU` is not wall time**, and `RLIMIT_NPROC` is per uid, not per
  sandbox. Do not default either one on.
* **Landlock does not hide `/proc` or create a PID namespace.** Reading
  `/proc/<harness>/environ` is the leak that `--unshare-pid` closes. Either add
  user namespaces or document a narrower boundary.
* **Landlock network deny needs ABI ≥ 4 (Linux 6.7).** Before that, the backend
  cannot honour `--unshare-net`.
* **`masked_home()` means "removed from the namespace" today.** A deny-based
  backend should rename it or keep the reporting honest.
* **Tests skip when the host cannot sandbox**, which is correct; do not turn a
  skip into a pass, and do not weaken an assertion to make CI green.
* **`crates/tools/src` uses tabs.** The test files under `crates/tools/test` do
  too. Do not run a repository-wide `cargo fmt`.
* **A temp directory in a test needs a `Scratch` guard bound to a name** — see
  `crates/tools/test/tools/mod.rs`; `let path = temp_dir("x").join(...)` drops the
  guard before the test writes.
* **Background jobs share every property.** `background_exec` calls the same
  constructor; a new backend or limit must work there too, or the unbounded path
  becomes the way around it.

## Order, estimate, and what each unlocks

| Task | Size | Status | Unlocks |
| --- | --- | --- | --- |
| 0. Windows fails closed | S | done | the docs stop lying; no silent wide-open path |
| 1. Resource limits | M | done | a runaway build cannot take the host down |
| 2. Landlock fallback | L | done | Linux hosts where `bwrap` cannot be installed |
| 3. Windows backend | L | done (runtime/CI pending) | Windows support at all, verified in CI |

If you have one evening: do Task 0 and the `/doctor` wording. If you have a
weekend: Task 1 with the memory limit. Landlock only after the `/proc` and
network decisions are written down and agreed, because those decide whether it is
a sandbox or a file-permission cache.
