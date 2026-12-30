# Built-in command packs: `basic-cmd` and `system-cmd`

**Status: proposal.** A design plan for making routine shell commands less
interruptive without weakening the command policy or sandbox. Nothing described
here is guaranteed to ship; the contents are the current design thinking.

## Decision

Treat `basic-cmd` and `system-cmd` as **built-in command packs**, not MCP servers. MCP is the protocol used to connect to external tool servers; these packs are harness-owned groupings of commands and their default policy. A pack is metadata and policy organization, not a new way to execute commands.

Keep execution on the existing `bash` → command-policy → `SandboxedCommand` path. Do not add an unsandboxed runner or make a new permission system for each pack. The existing `RunCommand` rules remain the authority for whether a command asks, is allowed, or is denied; the sandbox remains the boundary on what an allowed process can access.

## Motivation

The default profile intentionally asks before running unlisted commands. That is a useful default for build tools, interpreters, and commands that can modify the system, but it makes harmless inspection commands such as `uname` or `df` unnecessarily noisy. Grouping reviewed commands into packs gives the project a discoverable way to explain and maintain these defaults, while retaining the existing per-program permission checks.

## Proposed pack contents

A pack should be a small, reviewed catalog of command names, descriptions, risk notes, and intended default decisions. It should not initially be user-extensible configuration or a dynamic plugin system.

| Pack | Purpose | Candidate contents |
| --- | --- | --- |
| `basic-cmd` | Low-risk shell conveniences and output shaping | Existing defaults such as `pwd`, `printf`, `test`, `true`, `false`, `[`, `head`, `tail`, `wc`, `sort`, `uniq`, `cut`, `tr` |
| `system-cmd` | Read-only host/system inspection | `uname`, `df` |

This reviewed initial catalog is intentionally conservative. A broad scan of
installed executables is not a safe way to create defaults: a program's name or
presence does not establish that every invocation is read-only. `du` is omitted
because it can traverse a large tree and consume substantial time and I/O. Do not
auto-allow mixed-purpose tools such as `ip`, `systemctl`, or `mount`, package
managers, interpreters, or build tools without a tested invocation-level policy.

These defaults are necessarily a curated list rather than an exhaustive
inventory of useful commands. Other commands continue to ask and can be approved
for the session/project through the existing permission flow.

### Important command-specific caveat

A program-level rule such as `allow_command("ip")` applies to every invocation of `ip`, not just `ip addr show`. Some programs mix inspection and mutation. Keep such programs asking unless the permission system gains a reliable, tested way to allow only reviewed invocation forms. Do not treat a hand-written string-prefix check as a security boundary.

`du` is normally read-only but may traverse a large tree and consume substantial time and I/O. Retain the command timeout/output limits and note that it is a potentially expensive operation; do not claim that “read-only” means “free of resource impact.”

## Behavior and boundaries

1. **No prompt for explicitly reviewed commands.** Add their `RunCommand` allow rules to the default session profile, before the `ask_command("*")` catch-all. Commands not in the pack continue to ask.
2. **Explicit denials continue to win.** Preserve the first-match ordering for vault and project restrictions and preserve explicit denied programs. A pack must not override a higher-priority deny.
3. **One execution path.** Pack commands still run via `bash` and the existing sandbox, including its environment allowlist, filesystem visibility, network isolation, timeout and output bounds.
4. **No claim of shell-level security.** `allows_bash` parses commands heuristically. It cannot inspect everything a shell, interpreter, alias, or script can do. Auto-allowing a command is a policy convenience, not proof that every invocation is harmless.
5. **No separate `@basic-cmd` / `@system-cmd` activation in the MVP.** Routine commands should be available through the normal default profile without the user having to activate a pack. Pack names organize and document the defaults; they do not grant extra capabilities when mentioned in a prompt.

## Implementation plan

### Phase 1 — reviewed defaults

- Define and document the two pack catalogs and their risk rationale.
- Add only accepted programs to `default_session_rules(cwd)` before its command catch-all.
- Ensure the sandbox exposes the required executable and its runtime dependencies on supported platforms. Permission approval alone does not make a missing executable available in the sandbox.
- Keep existing denied-command behavior and the default ask for all unlisted commands.
- Add policy tests showing a candidate safe command is allowed, an unlisted command still asks, an explicit deny still denies, and a mixed command line is evaluated as expected.
- Add or update sandbox tests/docs for representative commands on each supported backend; refuse rather than falling back to an unsandboxed process if a backend cannot provide the intended confinement.

### Phase 2 — consider narrow invocation support only if needed

If users still need no-prompt invocations of mixed-purpose programs, first identify concrete commands and safe argument forms. Consider a structured command policy or a dedicated, narrowly scoped inspection tool instead of broadening program-level allow rules. Any argument-aware policy must be tested against quoting, chaining, wrappers, and platform differences, and must not be presented as a replacement for sandboxing.

## Configuration and future extensibility

Do not add a configurable pack framework in the first implementation. The current built-in policy is easier to review and test as code. If future packs are needed, define a stable manifest shape that can only narrow policy when supplied by a project/repository. A project-controlled file must never be able to add an `allow` rule: repository content is untrusted, and permission ordering is security-sensitive.

Actual third-party tools belong in the existing MCP client rather than being relabeled as built-in packs. Keep the distinction clear in help and documentation:

- **Built-in command pack:** reviewed grouping of commands executed through the harness's existing `bash` tool and sandbox.
- **MCP server:** external process that advertises tools over the Model Context Protocol and is activated through `@mcp:<name>`.

## Acceptance criteria

- `uname` and the chosen `df` invocation do not ask in a normal new session, if included in the reviewed initial allowlist.
- An unlisted command (for example, `cargo`) still asks under the default profile.
- `ip` and other mixed-purpose commands do not become broadly allowed by accident.
- Explicit project/session denies still take effect.
- No supported execution path bypasses the existing sandbox, timeout, output cap, or environment restrictions.
- Documentation describes pack contents as a convenience allowlist, not a security boundary.
