use super::*;

/// Maps a tool call to the target action it represents, if any.
///
/// Path-based tools are checked against the path they touch (defaulting to the
/// working directory when the argument is omitted). Tools with no filesystem,
/// command, or network target (the knowledge tools) return `None`: the tool
/// axis decides them, and inventing a command target would deny them by
/// accident.
pub(crate) fn action_for_tool(tool_name: &str, args: &Value) -> Option<Action> {
    let arg = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
    let path_or_cwd = |key: &str| match arg(key) {
        "" => ".",
        path => path,
    };
    match tool_name {
        "read_file" | "read_lines" => Some(Action::read_file(arg("path"))),
        "list_dir" | "grep" => Some(Action::read_file(path_or_cwd("path"))),
        "find_files" => Some(Action::read_file(path_or_cwd("base"))),
        "write_file" | "str_replace" => Some(Action::write_file(arg("path"))),
        "bash" => Some(Action::run_command(arg("command"))),
        "execute" => Some(Action::run_command(arg("program"))),
        "web_fetch" => Some(Action::network(arg("url"))),
        "web_search" => Some(Action::network(arg("query"))),
        // A directory request is answered by the user, not by the path policy;
        // `run_turn` supplies the display action from the grant instead.
        "request_access" => None,
        // TODO items live in session memory, not on disk, so they use a
        // synthetic `todo:todos` target under the normal read/write kinds.
        "todo_list" => Some(Action::read_file(TODO_TARGET)),
        "todo_add" | "todo_toggle" | "todo_rename" | "todo_remove" => {
            Some(Action::write_file(TODO_TARGET))
        }
        // The knowledge tools have no target axis; the tool axis governs them.
        "recall" | "note_add" | "note_search" | "memory_add" | "memory_search" => None,
        // A delegation names an agent, not a path or a command: the tool axis
        // governs it, and the sub-agent's own calls carry the real targets.
        "subagent" => None,
        _ => None,
    }
}

/// The full command line for the tools that run one, so the shell policy can
/// inspect every program in it.
pub(crate) fn command_for_tool(tool_name: &str, args: &Value) -> Option<String> {
    let arg = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
    match tool_name {
        "bash" => Some(arg("command").to_string()),
        "execute" => {
            let program = arg("program");
            let args = args
                .get("args")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            Some(if args.is_empty() {
                program.to_string()
            } else {
                format!("{program} {args}")
            })
        }
        _ => None,
    }
}

/// The permission policy for one tool call: the session's own rules, preceded
/// by allow rules derived from its directory grants.
///
/// A grant is the sandbox counterpart of a rule. Without this, a directory the
/// user approved for `bash` would still be rejected for `write_file`, because
/// the default profile denies every absolute write before the generic allow
/// rules are reached.
pub(crate) fn policy_for_session(session: &Session) -> Policy {
    if session.permissions.is_empty() {
        return Policy::allow_all();
    }
    let mut rules = Vec::new();
    for grant in tools::sandbox::access_grants() {
        let path = grant.path.trim_end_matches('/').to_string();
        rules.push(Rule::allow_read(path.clone()));
        rules.push(Rule::allow_read(format!("{path}/**")));
        if grant.write {
            rules.push(Rule::allow_write(path.clone()));
            rules.push(Rule::allow_write(format!("{path}/**")));
        }
    }
    Policy::new()
        .with_rules(rules)
        .with_rules(session.permissions.iter().cloned())
}

/// The grant a `request_access` call asks for, or `None` when its arguments are
/// malformed or the path does not exist. The tool reports those cases itself,
/// so they must not produce a permission prompt.
pub(crate) fn access_grant_for_args(args: &Value) -> Option<AccessGrant> {
    let path = args.get("path").and_then(Value::as_str)?;
    let write = match args
        .get("access")
        .and_then(Value::as_str)
        .unwrap_or("read")
    {
        "read" => false,
        "write" => true,
        _ => return None,
    };
    let canonical = std::fs::canonicalize(path).ok()?;
    let canonical = canonical.to_string_lossy().to_string();
    // The tool rejects these too; returning `None` here means the user is not
    // asked to approve a directory that cannot be granted.
    if canonical == "/" || !std::path::Path::new(&canonical).is_dir() {
        return None;
    }
    Some(if write {
        AccessGrant::write(canonical)
    } else {
        AccessGrant::read(canonical)
    })
}

/// True when an existing grant already covers `wanted`, so asking again would
/// only cost the user another prompt.
pub(crate) fn already_granted(wanted: &AccessGrant) -> bool {
    tools::sandbox::access_grants()
        .iter()
        .any(|grant| grant.covers(wanted))
}

/// The result written for a tool call that a cancelled turn does not run.
///
/// Every tool call the model made gets a result row, because an unanswered
/// tool call leaves the store in a half-written state. This is pure so it can
/// be tested without an HTTP server.
pub(crate) fn cancellation_result(tool_name: &str) -> String {
    format!("[tool error: {tool_name}] cancelled before this tool ran")
}

/// Appended to every refusal so the model cannot mistake a decision for a
/// transient error and spend a request discovering it is still refused.
pub(crate) const NOT_RETRYABLE_HINT: &str =
    "This is a policy decision, not a transient failure: retrying it in this turn \
     cannot succeed and only wastes a request.";

/// A refusal whose cause is worth naming: a reason plus the shared hint.
///
/// `reason` is already a complete denial sentence, so it is not reformatted.
pub(crate) fn refused_result(tool_name: &str, reason: &str) -> String {
    format!("[tool error: {tool_name}] {reason}\n{NOT_RETRYABLE_HINT}")
}

/// Why a tool call was refused, so the message can name the right cause.
///
/// The distinction is not cosmetic: `bash ls` and a session without the `bash`
/// tool at all both end up as "permission denied: command ls", and the old
/// message guessed "shell commands are denied in this session" for both. In a
/// session where `cd`, `echo` and `cargo` are allowlisted that sentence is
/// simply false, and it points the model at `list_dir` when the built-in read
/// tools may be denied too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DenialCause<'a> {
    /// The tool axis refused the tool itself, so nothing about this tool works.
    Tool,
    /// The tool is allowed; a program inside its command line was not.
    Programs(&'a [String]),
    /// Anything else: a target path, a URL, a todo target.
    Target,
}

/// The result written for a tool call the policy refused, with the shell hint
/// added when `bash` itself is what was refused.
///
/// A denial is a *decision*, not a failure: the same call cannot succeed later
/// in the same turn, because the rules it was judged against cannot change
/// (see the note on `denied_tools` in `inner.rs`). The old message read
/// "permission denied: bash ls", which looks like a transient error, so a model
/// retried it — and every retry is a paid request. One delegation spent four
/// requests in three seconds re-issuing a denied `ls` before the burst tripped
/// the provider's rate limit and killed the run.
pub(crate) fn denied_result(tool_name: &str, reason: &str, cause: DenialCause<'_>) -> String {
    let mut text = refused_result(tool_name, reason);
    if tool_name != "bash" {
        return text;
    }
    match cause {
        // The `bash` tool itself is not available: nothing about the shell works.
        DenialCause::Tool => text.push_str(
            "\nShell commands are denied in this session; use the built-in file \
             tools (read_file, read_lines, grep, list_dir, find_files) instead of \
             ls, cat, grep or find.",
        ),
        // Only these programs are banned, because a built-in does the job better.
        // Denying one program says nothing about the rest of the shell, so the
        // hint must not claim the session is shellless.
        DenialCause::Programs(programs) if !programs.is_empty() => {
            let names: Vec<&str> = programs.iter().map(String::as_str).collect();
            text.push_str(&format!(
                "\nThe shell itself is available: only these programs are denied — {} — because a \
                 built-in tool replaces each one. Use read_file, read_lines, grep, list_dir or \
                 find_files for reading, and str_replace or write_file for editing.",
                names.join(", ")
            ));
        }
        _ => {}
    }
    text
}
