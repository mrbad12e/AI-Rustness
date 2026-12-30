# The bash sandbox

**Status: implemented.** What a `bash` tool call can touch once the permission
policy has said yes, and why the answer is smaller than "the whole filesystem".

Companion documents: [`permissions.md`](permissions.md) — *may this call run?*;
[`tools.md`](tools.md) — *what the tools do*. This one is about the second
boundary: `crates/tools/src/sandbox.rs`.

## At a glance

| Path | `bash` can read | `bash` can write |
| --- | --- | --- |
| the launch project | yes | yes |
| `/tmp` | yes | yes |
| `/usr`, `/etc`, `/opt`, `/sys`, `/dev`, `/proc` | yes (read-only) | no |
| `CARGO_HOME`, `RUSTUP_HOME` | yes (read-only) | no |
| `~/.agents/skills` | yes (read-only) | no |
| a `request_access` grant | yes | only if granted `write` |
| `$HOME` (everything else) | **no** | no |
| `/run` (ssh-agent, session bus) | **no** | no |
| `/tmp/.X11-unix` | **no** | no |
| another checkout / `/mnt` sibling | **no** | no |
| the network | **yes** | n/a |

A command can reach the internet, but cannot read the provider credentials or
write outside the project, `/tmp`, and an explicit directory grant.

### Privacy and permissions, in one paragraph

A command can reach the internet, but cannot read `~/.agents/credential`
(API keys) or write outside the project, `/tmp`, and an explicit directory
grant. The sandbox is the real boundary: `allow_command("bash")` plus
`allow_command("*")` still cannot write outside the launch directory and `/tmp`.
Directory grants via `request_access` are stored on the session row (`a`) or in
`<cwd>/.agents/settings.json` (`p`).


## TL;DR

| Path | `bash` can read | `bash` can write |
| --- | --- | --- |
| the launch project | yes | yes |
| `/tmp` | yes | yes |
| `/usr`, `/etc`, `/opt`, `/sys`, `/dev`, `/proc` | yes (read-only) | no |
| `CARGO_HOME`, `RUSTUP_HOME` | yes (read-only) | no |
| `~/.agents/skills` | yes (read-only) | no |
| an `request_access` grant | yes | only if granted `write` |
| `$HOME` (everything else) | **no** | no |
| `/run` (ssh-agent, session bus) | **no** | no |
| `/tmp/.X11-unix` | **no** | no |
| another checkout / `/mnt` sibling | **no** | no |
| the network | **yes** | n/a |

A command can reach the internet, but cannot read the provider credentials or
write outside the project, `/tmp`, and an explicit directory grant. It *can* still
run a deny-listed program (`ls`, `sed`, …) if a granted interpreter launches it;
that is a policy-nudge bypass, not an escape — the child is confined by the same
root.

## Platform support

| Target | Backend | Resource limits |
| --- | --- | --- |
| Linux | `bwrap`, preceded by `prlimit` when a ceiling is set | yes |
| Linux, opt-in | Landlock (`HARNESS_SANDBOX_BACKEND=landlock`) | yes |
| macOS | `sandbox-exec` (seatbelt) | no |
| Windows | AppContainer profile + Job Object | yes |
| anything else | **refused** | n/a |

Which Linux backend a command gets is decided once, by `choose_backend`, and
`availability()` goes through the same function, so `/doctor` cannot promise a
shell the next `bash` call refuses.

A missing backend is fatal, never a fallback. `bash` and `background_exec` both go
through `SandboxedCommand::new`, and an unsandboxed command would hand a granted
interpreter the real `$HOME`, the network and every inherited secret — silently.
So on a target with no backend every call returns an error naming the platforms
that do work; the type itself cannot represent an unconfined command.

### Windows: AppContainer and a Job Object

Windows has no `bwrap`/`sandbox-exec` equivalent, so `crates/tools/src/sandbox/windows.rs`
builds the confinement from two primitives:

- **AppContainer** is the filesystem and network boundary. A profile named
  `my-rust-harness-sandbox` is created once per process and its SID is granted
  access to the launch directory (`modify`), `%TEMP%` (`modify`), the session's
  directory grants, and `~/.agents/skills`, `CARGO_HOME` and `RUSTUP_HOME`
  read-only. `%USERPROFILE%` gets no grant, so `~/.ssh`, `~/.aws` and
  `~/.agents/config.json` are denied. The child receives the `internetClient`
  and `privateNetworkClientServer` capability SIDs so dependency managers can
  reach package registries.
- **Job Object** is the lifecycle and resource boundary. It carries
  `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (the `--die-with-parent` equivalent),
  `ACTIVE_PROCESS` and process/job memory limits from the same
  `HARNESS_SANDBOX_*` variables, and `TerminateJobObject` kills the whole tree on
  a timeout. The process is created `CREATE_SUSPENDED`, assigned to the job, then
  resumed, so a fast command cannot exit before the assignment.

The grants are ACL entries added with `icacls`, so **they persist on the
user's directories** after the process exits; the stable profile name means a
later run reuses them instead of duplicating them. That is a real side effect,
not a bug, and it means a **one-turn grant is not one-turn on Windows**: the ACE
outlives the approval, exactly like a session or project grant. Revoke it with
`icacls <dir> /remove:g *<profile-sid>` if that matters. Grants are additive,
like Landlock's rules: a read-only grant inside a writable directory cannot
narrow it.

`std::process::Command` is not used to start the child. An AppContainer token is
a `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES` process attribute, and
`CommandExt::raw_attribute` is still unstable, so the backend builds the
attribute list, pipes, environment block and quoted command line itself and
calls `CreateProcessW`. `ChildProcess` in `sandbox.rs` hides the difference from
`run`/`run_output`/`spawn_output`, which keep their signatures.

## Two boundaries

```
model tool call
      │
      ▼
chat::run_turn ── Policy (crates/permissions) ── Allowed / Denied / Ask
      │
      ▼
execute_tool ── bwrap (crates/tools/src/sandbox.rs) ── what it can touch
```

The policy reads the **command string** and decides which programs may run. It
is a nudge, not a parser: it sees `python3` and never the child that
`python3 -c 'subprocess.run([...])'` starts. The sandbox is the boundary that
does not depend on reading the command.

The two are deliberately independent: a permissive policy does not widen the
sandbox, and a narrow sandbox does not make a permissive policy safe. See
[`permissions.md`](permissions.md#the-layers).

## The root is a whitelist

The first version ran the command under `--ro-bind / /`: the whole host was
read-only but *readable*. That was enough to stop writes, and the `$HOME` mask
stopped the credential directory, but it left every world-readable path
available: other checkouts, `/var`, `/mnt`, `/srv`, and the harness process's
own `/proc/<pid>/environ`.

The current root is a throwaway `--tmpfs /` with only these mounted into it, in
order:

| Mount | Why |
| --- | --- |
| `/usr` | the dynamic loader, shells, `python3`, `gcc`, `make`, `rg`, coreutils |
| `/etc` | `ld.so.cache`, `passwd`/`group`, `nsswitch.conf` |
| `/opt`, `/sys` | distro/toolchain layouts and the CPU-topology probes some tools make |
| `/bin`, `/sbin`, `/lib`, `/lib32`, `/lib64`, `/libx32` | usr-merge names recreated as symlinks into `/usr` (or bound read-only on a non-merged distro) |
| `--dev /dev`, `--proc /proc` | device nodes and a procfs for the sandbox's own PID namespace |
| `/tmp` | the host `/tmp`, shared read-write so temp files behave like the host and are visible to the file tools and `Ctrl-B` |
| the launch project | read-write |
| `CARGO_HOME`, `RUSTUP_HOME` | read-only; a build cannot replace the toolchain it runs |
| `HARNESS_SANDBOX_PREFIXES` | read-only; extra tool prefixes such as `bun` or PostgreSQL |
| `~/.agents/skills` | read-only; a session is told where its skills are |
| `request_access` grants | read-only or read-write, deepest last |

Everything else simply does not exist for the command. `/run` is not in the
list, so the ssh-agent and the session bus are gone; `/tmp/.X11-unix` would
survive the `/tmp` bind, so it gets an explicit `--tmpfs`.

### Flags that matter

- `--die-with-parent --new-session` — the command cannot outlive the harness,
  and the timeout can kill its whole process tree.
- No `--unshare-net` — sandboxed commands keep the host network namespace so
  dependency managers can download packages. The command policy still asks before
  programs such as `curl` and `wget` run.
- `--unshare-pid` — the command gets its own PID namespace. `/proc` then lists
  only the sandbox, so the harness process's `/proc/<pid>/environ` (which holds
  provider tokens and session sockets) is not readable.
- `--chdir <project>` — the working directory is the launch project, not the
  harness's.

### The custom-prefix exception

`bind_allowed_programs` resolves the programs the default profile allows without
asking (`head`, `tail`, `wc`, `sort`, `uniq`, `cut`, `tr`, …). If one
resolves outside the system tree, its prefix is mounted read-only. This exists
for a toolchain installed under a custom prefix, which reads
`<prefix>/libexec` and `<prefix>/share`; binding only the binary would make
`x --version` work and a subcommand fail. Programs that are *not* on the
allow-list (a custom `git`, `bun`, `java`, `node`, `pip`) are not bound — grant their
directory with `request_access` if a task needs them.

To bind a whole toolchain prefix for every command without per-session grants,
list it in `HARNESS_SANDBOX_PREFIXES` (colon-separated, like `PATH`), for example
`HARNESS_SANDBOX_PREFIXES=/opt/bun:/opt/postgresql-18`. Each existing directory is
mounted read-only the same way `CARGO_HOME` and `RUSTUP_HOME` are, after the home
mask on bwrap and as a read rule on Landlock. `/` is ignored (binding it would undo
the whitelist root) and missing entries are skipped, matching `bind_allowed_programs`.
A toolchain whose shared libraries live under the prefix also needs its library
path in `LD_LIBRARY_PATH`, which the sandbox environment allowlist passes through.

## Tectonic cache reuse (Linux Bubblewrap)

When Bash asks to run `tectonic` (including an absolute path) and the standard
`~/.cache/tectonic` directory exists, **c** in the TUI or line REPL allows
that command once and remembers cache reuse across **all projects**. The
normal answers do not opt in. The cache action is shown in bold on its own line,
with a separate cross-project sharing disclosure; `c` is enabled only when that
complete disclosure is visible. This is not a program allowance: future commands
still follow ordinary policy. Already allowed programs do not trigger a prompt.
Custom cache locations and symlinked cache directories are not supported.

Bubblewrap mounts only this cache over the temporary home. OverlayFS reads the
host files and stores new files, copies of changed files and deletion markers
under `~/.agents/tectonic-overlay/upper`. Those changes can shadow future host
updates. Do not update the host cache while the overlay is mounted. A second
simultaneous harness mount reports busy; retry after the first command exits.
Bubblewrap must support `--overlay` and the kernel and backing filesystem must
permit the mount. A mount failure does not fall back to a writable host bind.

**Trust boundary:** the selector looks for a program named `tectonic`, not a
verified executable. The entire matching Bash call, including children and
background jobs, can read these files and change the shared overlay. Only opt in
if all projects that can run such calls can trust each other's cache writes.
To revoke, remove the empty `~/.agents/tectonic-overlay/approved` directory
from your own terminal. To also discard the private changes, remove the entire
`~/.agents/tectonic-overlay` directory while no cache jobs are running.

## The Landlock backend (opt-in)

Landlock is an unprivileged Linux LSM: a process restricts *itself*, and every
child it starts inherits the restriction. The backend exists for hosts where
`bwrap` cannot be installed — distributions that disable unprivileged user
namespaces, containers without the helper, hardened kernels.

It is **opt-in** and never chosen silently:

| `HARNESS_SANDBOX_BACKEND` | Result |
| --- | --- |
| unset / `auto` (default) | `bwrap`, or **refuse** when it is missing |
| `bwrap` | `bwrap`, or refuse |
| `landlock` | Landlock, even when `bwrap` is installed (otherwise the switch could not be tried) |
| anything else | an error naming the accepted values |

Landlock ABI 1 or newer is sufficient because this backend no longer applies network
restrictions.

The rules are the same shape as the bwrap mounts — the system tree read-only, the
project and `/tmp` read-write, `~/.agents/skills`, `CARGO_HOME` and `RUSTUP_HOME`
read-only, every `HARNESS_SANDBOX_PREFIXES` prefix read-only, and every
`request_access` directory grant (read or read-write) — imposed
in the child between `fork` and `exec`. Networking stays enabled.
A ruleset that is not *fully enforced* aborts the exec, so the command never runs
unconfined.

### How it is narrower than bwrap

This is the honest list, and the reason for the opt-in:

| Property | `bwrap` | Landlock |
| --- | --- | --- |
| `$HOME` | removed from the namespace — does not exist | **exists but unreadable** (`EACCES`); `stat` still answers |
| `/proc` | new PID namespace; harness `/proc/<pid>/environ` invisible | not granted, so unreadable — but there is **no PID namespace** |
| paths outside the rules | absent | visible to `stat`, unreadable |
| `/tmp/.X11-unix` | masked | **reachable** (`/tmp` is granted; Landlock has no deny rule) |
| read-only grant inside a writable path | narrows it (deepest mount wins) | **cannot narrow** (rules are a union) |
| process tree on timeout | `--die-with-parent` | process group only; a `SIGKILL` of the harness can orphan children |
| network | enabled | enabled (network rights are not handled by Landlock) |

`masked_home()` still reports the home directory, with the "no rule covers it"
meaning rather than "removed from the namespace". `/tmp/.X11-unix` is
deliberately *not* reported: matching bwrap's namespace isolation here would
require user namespaces.

## Resource limits

`bwrap` bounds *time* (through the harness's timeout) and nothing else: a
runaway `cargo build`, a JS build, or a `yes | head` mistake could exhaust the
host's memory or fork-bomb the account. Every Linux command therefore runs under
a `prlimit` ceiling applied **before** `bwrap`:

```
prlimit --as=<bytes> [--cpu=<secs>] [--nproc=<n>] -- bwrap <argv>
```

`prlimit` execs the next program, so the PID, the process group and
`--die-with-parent` are unchanged: bwrap still owns the sandbox. `RLIMIT_*` is
inherited across `exec`, so every process the command starts carries the ceiling
and none of them can raise it.

| Dimension | Limit | Default | Override |
| --- | --- | --- | --- |
| address space | `RLIMIT_AS` | **8 GiB** | `HARNESS_SANDBOX_MEMORY_MB` |
| CPU seconds | `RLIMIT_CPU` | off | `HARNESS_SANDBOX_CPU_SECS` |
| processes | `RLIMIT_NPROC` | off | `HARNESS_SANDBOX_MAX_PROCS` |

`0` disables a dimension, and an unparseable value keeps the default: a typo
must not quietly remove a ceiling. The defaults are what they are because each
dimension has a way of biting the wrong user:

- `RLIMIT_AS` is virtual address space, not resident memory. The JVM, Go's
  runtime and some allocators reserve far more than they touch, so the ceiling
  is generous — lower it if you know your builds' footprint.
- `RLIMIT_CPU` counts CPU seconds summed across every thread, so a 16-core build
  burns it 16x faster than a single-threaded one. Off, because a low default
  kills legitimate work.
- `RLIMIT_NPROC` counts per **uid**, not per sandbox, so the user's other
  processes count against it. A value low enough to stop a fork bomb can also
  stop the desktop session from starting its next app.

Two rules keep the limit honest:

- **A ceiling that cannot be applied refuses the command.** If `prlimit` is not
  installed while any dimension is set — memory is set by default — `new`
  returns an error instead of running unbounded. Install util-linux or set
  `HARNESS_SANDBOX_MEMORY_MB=0`.
- **A resource kill is not a timeout.** `SandboxedCommand::run` names a signal
  exit as a signal, so the model is not told to raise `timeout_secs` for a
  command a ceiling killed.

`/doctor` prints the effective values, for example:

```
sandbox  [ok]  bubblewrap is available (/usr/bin/bwrap); 8192 MiB address space,
              no CPU limit, no process limit via /usr/bin/prlimit
```

**macOS applies no resource limits.** `sandbox-exec` has no `prlimit`, and
`RLIMIT_AS` is not reliably enforced there, so `limits()` reports none rather
than claiming a ceiling the platform ignores.

## The environment is an allowlist

`apply_sandbox_env` calls `env_clear()` and re-adds only:

`PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TERM`, `COLORTERM`, `LANG`,
`LANGUAGE`, `TZ`, `CARGO_HOME`, `RUSTUP_HOME`, `LD_LIBRARY_PATH`, plus every `LC_*`.

Windows needs a different list (`SANDBOX_ENV_WINDOWS` and
`apply_sandbox_env_windows`): `SystemRoot`, `windir`, `SystemDrive`, `ComSpec`,
`PATHEXT`, `TEMP`/`TMP`, `USERPROFILE`, `ProgramFiles*`, `ProgramData` and the
same `CARGO_HOME`/`RUSTUP_HOME`/`LC_*` entries. Without `SystemRoot` and
`ComSpec` even `cmd.exe` cannot start. `USERPROFILE` is passed as a path even
though the AppContainer denies the directory, because tools expect the variable
to exist.

The harness process carries provider tokens and session sockets; a granted
interpreter can print any variable it inherits. So `KAGGLE_API_TOKEN`,
`SSH_AUTH_SOCK`, `DBUS_SESSION_BUS_ADDRESS`, `XAUTHORITY`, `DISPLAY`, and
`GIT_ASKPASS` do not reach a command. `HOME` stays the real path because the
directory under it is already the empty tmpfs, and tools need a writable `~`.

Clearing the environment hides the *path* to a socket; the root (and the X11
mask) removes the socket itself. Both are needed: a determined program can guess
`/run/user/<uid>/bus`.

## The home mask

`mask_home` replaces the whole home directory with `--tmpfs <home>` and then
re-binds only:

- `<home>/.agents/skills` read-only,
- `CARGO_HOME` (else `<home>/.cargo`) read-only,
- `RUSTUP_HOME` (else `<home>/.rustup`) read-only,
- the project itself when it lives under the home directory (`~/src/project`).

The old version masked only `<home>/.agents` and returned early when that
directory was missing, which handed back a home that was fully readable. The
absence of `.agents` is now only a reason to skip the skills bind, never to skip
the mask.

`SandboxedCommand::masked_home()` and `masked_runtime()` report what was hidden,
so the trade-off is visible at the call site. A failed `bash` command whose
stderr says "No such file or directory" or "command not found" gets a hint
naming the masked home and pointing at `request_access`: without it a path that
exists on the host (for example `~/myenv/bin/python`) looks simply missing, and
the model reports that instead of asking for the directory.

## What the policy still controls

The sandbox says what a process may touch; the policy says which *programs* may
run in the first place. In the default profile:

- **allowed without a prompt:** `cd`, `pwd`, `echo`, `printf`, `test`,
  `true`, `false`, `[`, `head`, `tail`, `wc`, `sort`, `uniq`, `cut`, `tr`,
  `uname`, `df` (the reviewed `system-cmd` pack). These are convenience
  defaults, not a shell-level security boundary; other programs still ask.
  See [`tool-packs.md`](tool-packs.md).
- **denied, with a pointer to the built-in:** `sed`, `awk`, `cat`, `grep`,
  `find`, `ls`, `touch`, `more`, `less`, `nl`.
- **ask first:** everything else (`git`, `cargo`, `rustc`, `python3`, `bun`, `rm`, …).

A denial is a policy decision, not a sandbox failure:

- `permission denied: command X …` — a rule decided it (for example `ls`).
- `permission denied by the user: command X` — a person answered the prompt.

## Interpreter grants are still launchers

Granting `python3` (or `cargo`, or `git`) means "this program may start any
program". The policy cannot see the child, so a denied `ls` still runs under
`python3 -c`. That is by design and disclosed in the approval prompt
(`Action::invokes_interpreter`, `ApprovalRequest::warning`).

What changed is the blast radius. The child is still inside the whitelist root:
it cannot read `$HOME`, `/run`, another checkout, or the harness environment, it
cannot write outside the project/`/tmp`/grant, and it has network access. A
network-using command may contact any host reachable by the harness. A deny-list
bypass is now an efficiency and audit concern, not a credential escape.

Full interception would need seccomp or a per-program sandbox profile. That is
out of scope here and is the honest remaining limitation.

## External directories

For anything outside the project and `/tmp`, the intended path is the model's
`request_access` tool:

1. The path must exist, be a directory, and not be `/`; `..` traversal is
   denied.
2. It always asks, even in a session with no rules — the request *is* the
   consent question.
3. Answers:
   - `y` — this turn only (in memory),
   - `a` — this session (stored on the session row),
   - `p` — this project (`<cwd>/.agents/settings.json`, every session in
     that working directory),
   - `n` / Esc — deny.
4. After approval both work: `bash` gets `--bind`/`--ro-bind`; the built-in file
   tools get matching allow rules, rebuilt by `policy_for_session` on every
   call.

`--prompt` and schedules use `DenyApprover`, so they can never approve a
directory request — they fail closed.

## The network

Sandboxed shell commands have network access by default on every supported backend.
This lets package managers fetch dependencies. Command policy remains separate:
programs such as `curl` and `wget` are not allowlisted, so their use prompts for
approval under the default profile. Approving a command does not limit which hosts
it can contact; networking is all-or-nothing at the sandbox boundary.

## Decision guide

- Read or edit a file in the project → **built-in tool** (`read_file`,
  `read_lines`, `str_replace`, `write_file`).
- Search the project → **`grep`/`find_files`**.
- Build, test, run git, or a pipeline → **`bash`**.
- Read a directory outside the project → **`request_access` (read)**, then a
  built-in tool; `bash` works too once granted, but the built-in keeps the
  output compact and policy-checked.
- Write outside the project → **`request_access` (write)**, then either.
- A toolchain outside `/usr`/`CARGO_HOME`/`RUSTUP_HOME` → add its prefix to
  `HARNESS_SANDBOX_PREFIXES`, grant its directory with `request_access`, or run it
  outside the sandbox.
- A command that must download dependencies → **`bash`**; networking is enabled,
  while commands such as `curl` and `wget` still ask first.

## What is not protected

- **Secrets in the repository or `/tmp`.** Both are readable by design. This
  design hides the user's credentials and session sockets, not a token committed
  to a checkout or written to a temp file.
- **The interpreter deny-list bypass.** See above.
- **The harness's own HTTP tools.** `web_fetch`/`web_search` are leader tools
  that use the harness's network, not the sandbox's. A sub-agent in the `repo`
  lane gets them removed.
- **macOS.** `sandbox-exec` gets the environment allowlist, but the seatbelt
  profile still allows all reads; the whitelist root and the resource limits are
  Linux/bwrap only.
- **Windows ACLs.** The AppContainer grants are persistent ACEs on the granted
  directories. A directory granted once stays readable/writable by that profile
  until the ACE is removed by hand. The backend also cannot hide `/proc`
  equivalents or prevent a granted interpreter from running another program; it
  bounds what that program can touch.
- **A compromised `bwrap` or kernel.** The sandbox is only as strong as the
  namespace primitives it uses.

## Code map

| Concern | Location |
| --- | --- |
| root, mounts, flags | `crates/tools/src/sandbox.rs` — `SandboxedCommand::new`, `bind_system_roots` |
| allow-listed program prefixes | `bind_allowed_programs`, `ALLOWED_PROGRAMS` |
| extra tool prefixes | `bind_extra_prefixes`, `extra_prefixes`, `HARNESS_SANDBOX_PREFIXES` |
| environment allowlist | `SANDBOX_ENV`, `apply_sandbox_env` |
| home mask | `mask_home` |
| runtime/X11 masks | `mask_runtime_sockets` |
| grants | `access_grants`, `ordered_grants`, `grant_directory` |
| resource limits | `ResourceLimits`, `resolve_prlimit`, `prlimit_args` |
| no-backend refusal | `SandboxedCommand::new`, `availability`, `PLATFORM_UNSUPPORTED` |
| backend choice | `Backend`, `choose_backend`, `resolve_backend` |
| Landlock | `landlock_ruleset`, `attach_landlock`, `landlock_abi` |
| Windows backend | `sandbox/windows.rs` — `Profile`, `grant_paths`, `spawn`, `WinChild` |
| Windows child handle | `ChildProcess` in `sandbox.rs` |
| policy | `crates/permissions/src/rules/defaults.rs` |
| grant-to-policy bridge | `crates/chat/src/turn/policy.rs` — `policy_for_session` |
| tests | `crates/tools/test/tools.rs` (sandbox section) |