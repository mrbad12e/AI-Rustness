use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use super::*;

/// Maps a tool call to the target action it represents, if any.
///
/// Path-based tools are checked against the path they touch (defaulting to the
/// working directory when the argument is omitted). Tools with no filesystem,
/// command, or network target (the knowledge tools) return `None`: the tool
/// axis decides them, and inventing a command target would deny them by
/// accident.
///
/// `resolve` selects which form of the path the action carries, and the two call
/// sites use both:
///
/// - `true` gives `permissions::resolve_path`'s answer — canonical, so `~` is
///   expanded and a symlink is reported as the file it points at. The policy
///   judges *this*, because it is what `std::fs` will actually open.
/// - `false` gives the raw argument, which is checked as well when the resolved
///   form is allowed. Resolution must only ever narrow a permission: if the model
///   writes a path the policy refuses as spelled, expanding or canonicalizing it
///   into something allowed would turn a refusal into a grant.
pub(crate) fn action_for_tool(tool_name: &str, args: &Value, resolve: bool) -> Option<Action> {
    let arg = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
    // `~` is not a path component the filesystem understands, and the literal
    // string `~/.agents/x` does not start with `/`, so `deny_read("/**")` used to
    // miss it entirely. Expanding here is what makes the deny apply.
    let path = |key: &str, fallback: &str| {
        let value = match arg(key) {
            "" => fallback,
            path => path,
        };
        if resolve {
            permissions::resolve_path(value)
        } else {
            value.to_string()
        }
    };
    match tool_name {
        "read_file" | "read_lines" | "read_image" => Some(Action::read_file(path("path", ""))),
        "list_dir" | "grep" => Some(Action::read_file(path("path", "."))),
        "find_files" => Some(Action::read_file(path("base", "."))),
        "write_file" | "str_replace" => Some(Action::write_file(path("path", ""))),
        // Generation writes at a path the model chose. Without one it writes into
        // the configured directory, which this layer cannot know, so the tool-axis
        // `ask_tool("generate_image")` is the whole decision — naming a path here
        // is what lets a project's write rules apply to the file it creates.
        "generate_image" => (!arg("path").is_empty()).then(|| Action::write_file(path("path", ""))),
        "bash" => Some(Action::run_command(arg("command"))),
        // A background job runs the same command line through the same sandbox,
        // so it is checked against the same program rules. Omitting this arm
        // would leave `deny_command("sed")` intact for `bash` and silently
        // unenforced for a job that starts faster, which is the one difference
        // between the two the model cannot see.
        "background_exec" => Some(Action::run_command(arg("command"))),
        "web_fetch" => Some(Action::network(arg("url"))),
        "web_search" => Some(Action::network(arg("query"))),
        // A directory request is answered by the user, not by the path policy;
        // `run_turn` supplies the display action from the grant instead.
        "request_access" => None,
        // An administrative request names a package or service, not a path or a
        // command, and the turn loop intercepts it before this is consulted. It
        // deliberately has no rule representation: a policy cannot grant, and
        // therefore cannot cache, administrative authority.
        "request_admin" => None,
        // TODO items live in session memory, not on disk, so they use a
        // synthetic `todo:todos` target under the normal read/write kinds.
        "todo_list" => Some(Action::read_file(TODO_TARGET)),
        "todo_add" | "todo_toggle" | "todo_rename" | "todo_remove" => {
            Some(Action::write_file(TODO_TARGET))
        }
        // The knowledge tools have no target axis; the tool axis governs them.
        // `semantic_search` reads the same three stores, and the one network call it
        // may make goes to the configured embedding endpoint — a destination this
        // layer cannot name without duplicating `app`'s config reading, so the tool
        // axis is the whole decision.
        "recall" | "note_add" | "note_search" | "memory_add" | "memory_search"
        | "semantic_search" => None,
        // A decision is answered in-process, not against a file or command: the
        // tool axis governs it.
        "decision_ask" | "multiple_ask" | "decision_list" => None,
        // A delegation names an agent, not a path or a command: the tool axis
        // governs it, and the sub-agent's own calls carry the real targets.
        "subagent" => None,
        _ => None,
    }
}

/// The tool arguments with every path expanded and canonicalized.
///
/// The policy is checked against the resolved path, and the tool must then be
/// given the same string or the check was about a different file than the one
/// opened. `~` has to arrive here expanded for the same reason: the file tools
/// pass their argument straight to `std::fs`, which has no idea what `~` means.
///
/// Only the three arguments that name a path are touched. Anything else the
/// model wrote — a `grep` pattern, a `str_replace` snippet — is passed through
/// byte for byte, because rewriting it would change what the tool does.
pub(crate) fn with_resolved_paths(tool_name: &str, args: &Value) -> Value {
    let key = match tool_name {
        "read_file" | "read_lines" | "list_dir" | "grep" | "write_file" | "str_replace" => "path",
        "find_files" => "base",
        _ => return args.clone(),
    };
    let Some(Value::String(raw)) = args.get(key) else {
        return args.clone();
    };
    let mut resolved = args.clone();
    resolved[key] = Value::String(permissions::resolve_path(raw));
    resolved
}

/// The full command line for the tools that run one, so the shell policy can
/// inspect every program in it.
pub(crate) fn command_for_tool(tool_name: &str, args: &Value) -> Option<String> {
    let arg = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
    match tool_name {
        "bash" => Some(arg("command").to_string()),
        // The shell policy reads the whole command line, so a job is inspected
        // exactly like a foreground call: same programs, same deny rules. The
        // omission this guards against has no visible symptom — a deny-listed
        // program would simply stop being checked whenever `&` was in the way.
        "background_exec" => Some(arg("command").to_string()),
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
    // Four groups, in this order, because the policy is first-match-wins:
    //
    // 1. the vault denies and the session's directory grants,
    // 2. the project's own `deny`/`ask` rules,
    // 3. the approvals the user recorded for this project,
    // 4. the session's stored rules (the default profile).
    //
    // The ordering is forced by the profile's shape: it ends in a catch-all
    // `allow_read("**")` / `ask_command("*")`, so anything placed after it is
    // unreachable. That is why the project's *narrowing* rules must come before
    // it — a `deny` for `gradle` behind `ask_command("*")` would never fire.
    //
    // The vault and the directory grants stay ahead of everything so a
    // repository, whose copy of the file arrives with `git clone`, cannot re-open
    // the credentials or widen a path beyond what the user granted.
    let mut rules = Vec::new();
    // The provider credentials are denied ahead of the grants, not after them.
    // A grant is a directory the user approved, and approving the home directory
    // would otherwise hand `~/.agents/credential/` over along with it.
    let vault = permissions::vault_rules();
    rules.extend(vault.read);
    rules.extend(vault.write);
    for grant in tools::sandbox::access_grants() {
        // A network grant is not a path: it changes the sandbox namespace, not
        // the file policy, so it contributes no rule here.
        if grant.network {
            continue;
        }
        let path = grant.path.trim_end_matches('/').to_string();
        rules.push(Rule::allow_read(path.clone()));
        rules.push(Rule::allow_read(format!("{path}/**")));
        if grant.write {
            rules.push(Rule::allow_write(path.clone()));
            rules.push(Rule::allow_write(format!("{path}/**")));
        }
    }
    // 2. The project's file may only narrow, so its rules go here: ahead of the
    //    profile so they can beat its catch-all, behind the vault so they cannot
    //    grant anything back.
    rules.extend(project_settings(session).rules());
    // 3. The user's approvals, which *do* grant. They sit behind the vault for the
    //    same reason, and ahead of the profile so an approved program stops asking.
    // A worker's attempt is its entire allowance. Project approvals must not
    // precede its tool deny or restore grants from a different session.
    if !session.agent.starts_with("swarm-worker:") {
        rules.extend(project_approvals(session));
        rules.extend(user_approvals(session).allow.iter().cloned());
    }
    // 4. The profile itself.
    rules.extend(session.permissions.iter().cloned());
    Policy::new().with_rules(rules)
}

/// Rules approved through "allow for this project" during this process.
///
/// The file is the durable half — `record_allowance` writes it for the next
/// session — while this keeps the *current* turn from re-asking for something the
/// user answered moments ago. An approval rewritten from the file would only take
/// effect after the cache was dropped, which is too late to stop a second prompt
/// in the same batch.
pub(crate) fn project_approvals(session: &Session) -> Vec<Rule> {
    let guard = project_approval_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.get(&session.cwd).cloned().unwrap_or_default()
}

/// Records a project-wide approval so the rest of this turn honours it.
pub(crate) fn remember_project_approval(cwd: &str, rules: Vec<Rule>) {
    let mut guard = project_approval_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let entry = guard.entry(cwd.to_string()).or_default();
    for rule in rules {
        if !entry
            .iter()
            .any(|existing| existing.kind == rule.kind && existing.pattern == rule.pattern)
        {
            entry.push(rule);
        }
    }
}

fn project_approval_cache() -> &'static Mutex<HashMap<String, Vec<Rule>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Vec<Rule>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Both settings files for one working directory, read once.
///
/// The project file is a repository's opinion and the approvals file is the
/// user's; they are cached together because every policy build needs both and
/// two locks would only add a lock-order question.
#[derive(Default)]
struct CachedSettings {
    project: permissions::Settings,
    user: permissions::Settings,
}

/// The user's recorded approvals for this session's project directory.
pub(crate) fn user_approvals(session: &Session) -> permissions::Settings {
    if session.agent.starts_with("swarm-worker:") {
        return permissions::Settings::default();
    }
    settings_for(&session.cwd).1
}

/// The directory grants that apply to one turn: the session's own, plus the
/// user's project-level grants from `~/.agents/projects/<key>.json`.
///
/// `run_turn_inner` installs this in the sandbox registry at the start of every
/// turn, which is also what makes `policy_for_session` add the matching path
/// rules. Keeping the merge here (rather than only in the registry) means a
/// resumed session and a fresh one agree, and a sub-agent running in the same
/// project sees the same directories the user approved.
///
/// `write` wins when the same path appears twice: a read answer must never
/// downgrade an earlier write grant.
pub(crate) fn turn_grants(session: &Session) -> Vec<AccessGrant> {
    merge_grants(&session.sandbox_grants, &user_approvals(session).access)
}

/// Merges two grant lists by path, widening `write` and preserving order.
pub(crate) fn merge_grants(session: &[AccessGrant], project: &[AccessGrant]) -> Vec<AccessGrant> {
    let mut grants = session.to_vec();
    for grant in project {
        match grants
            .iter_mut()
            .find(|existing| existing.path == grant.path)
        {
            Some(existing) => existing.write |= grant.write,
            None => grants.push(grant.clone()),
        }
    }
    grants
}

/// `<cwd>/.agents/settings.json` for this session's working directory.
pub(crate) fn project_settings(session: &Session) -> permissions::Settings {
    settings_for(&session.cwd).0
}

/// The project settings and the user's approvals, in that order.
fn settings_for(cwd: &str) -> (permissions::Settings, permissions::Settings) {
    let cache = settings_cache();
    if let Some(cached) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(cwd) {
        return (cached.project.clone(), cached.user.clone());
    }
    // Read outside the lock: the files touch the filesystem, and the cache must
    // not be held across I/O.
    let files = permissions::ProjectSettings::new(std::path::Path::new(cwd));
    let project = files.load_project();
    let user = files.load_user();
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard.entry(cwd.to_string()).or_insert_with(|| {
        Arc::new(CachedSettings {
            project: project.clone(),
            user: user.clone(),
        })
    });
    // A concurrent builder may have inserted first; its value is equivalent.
    (entry.project.clone(), entry.user.clone())
}

/// Forgets the cached settings for `cwd`, so the next policy reads the files again.
pub(crate) fn forget_project_settings(cwd: &str) {
    settings_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(cwd);
}

fn settings_cache() -> &'static Mutex<HashMap<String, Arc<CachedSettings>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<CachedSettings>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The grant a `request_access` call asks for, or `None` when its arguments are
/// malformed or the path does not exist. The tool reports those cases itself,
/// so they must not produce a permission prompt.
pub(crate) fn access_grant_for_args(args: &Value) -> Option<AccessGrant> {
    if args
        .get("network")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Some(AccessGrant::network());
    }
    let path = args.get("path").and_then(Value::as_str)?;
    let write = match args.get("access").and_then(Value::as_str).unwrap_or("read") {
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
pub(crate) const NOT_RETRYABLE_HINT: &str = "This is a policy decision, not a transient failure: retrying it in this turn \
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
    /// The tool is allowed but the path it touches is not. Unlike the other
    /// target denials this can become allowed mid-turn through `request_access`,
    /// so the message names that next step.
    Path,
    /// Anything else: a URL or a todo target.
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
        if cause == DenialCause::Path {
            // The default profile denies absolute paths outside the launch
            // directory and /tmp with no way to know the model could ask. Only
            // say this for ordinary paths: credentials stay denied even after a
            // grant, so sending the model to request_access for them would just
            // burn a prompt that cannot succeed.
            if !reason.contains("/.agents/credential") {
                text.push_str(
                    "\nIf this path is outside the launch directory and /tmp, call \
                     request_access with the directory (and `read` or `write` access) so the \
                     user can grant it; the built-in tools and bash both need that grant.",
                );
            }
        }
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
                 find_files for reading, and str_replace or write_file for editing. If the file \
                 is outside the launch directory and /tmp, call request_access with its directory \
                 first.",
                names.join(", ")
            ));
        }
        _ => {}
    }
    text
}
