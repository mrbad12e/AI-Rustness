use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use super::*;

/// Maps a tool call to the target action it represents, if any.
///
/// Path-based tools are checked against the path they touch (defaulting to the working
/// directory). Tools with no filesystem, command or network target return `None`: the
/// tool axis decides them, and inventing a target would deny them by accident.
///
/// `resolve` selects which form of the path the action carries, and both are used:
/// `true` gives the canonical path, which is what `std::fs` will actually open;
/// `false` gives the raw argument. Resolution must only ever narrow a permission —
/// expanding a path the policy refuses would turn a refusal into a grant.
pub(crate) fn action_for_tool(tool_name: &str, args: &Value, resolve: bool) -> Option<Action> {
    let arg = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
    // `~` is not a component the filesystem understands, and the literal string
    // `~/.agents/x` does not start with `/`, so `deny_read("/**")` used to miss it.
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
        // Generation writes at a path the model chose. Without one it writes into the
        // configured directory, which this layer cannot know, so the tool-axis
        // `ask_tool("generate_image")` is the whole decision.
        "generate_image" => (!arg("path").is_empty()).then(|| Action::write_file(path("path", ""))),
        "bash" => Some(Action::run_command(arg("command"))),
        // A background job runs the same command line through the same sandbox, so it
        // is checked against the same program rules: otherwise `deny_command("sed")`
        // holds for `bash` and is silently unenforced for a job.
        "background_exec" => Some(Action::run_command(arg("command"))),
        "web_fetch" => Some(Action::network(arg("url"))),
        "web_search" => Some(Action::network(arg("query"))),
        // A directory request is answered by the user, not by the path policy; `run_turn`
        // supplies the display action from the grant instead, and an administrative
        // request names a package or service that the turn loop intercepts before this
        // is consulted. Neither has a rule representation: a policy cannot grant, and
        // therefore cannot cache, administrative authority.
        "request_admin" => None,
        // TODO items live in session memory, not on disk, so they use a
        // synthetic `todo:todos` target under the normal read/write kinds.
        "todo_list" => Some(Action::read_file(TODO_TARGET)),
        "todo_add" | "todo_toggle" | "todo_rename" | "todo_remove" => {
            Some(Action::write_file(TODO_TARGET))
        }
        // The knowledge tools have no target axis; the tool axis governs them.
        // `semantic_search`'s one network call goes to the configured embedding
        // endpoint, a destination this layer cannot name without duplicating `app`.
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
/// The policy is checked against the resolved path, so the tool must be given the same
/// string or the check was about a different file than the one opened. `~` has to
/// arrive expanded for the same reason: the file tools pass the argument straight to
/// `std::fs`. Only the three path arguments are touched; a pattern or snippet is passed
/// through byte for byte.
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

/// The full command line for the tools that run one, so the shell policy can inspect
/// every program in it.
pub(crate) fn command_for_tool(tool_name: &str, args: &Value) -> Option<String> {
    let arg = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
    match tool_name {
        "bash" => Some(arg("command").to_string()),
        // A job is inspected exactly like a foreground call: same programs, same deny
        // rules. A skip here has no visible symptom — a deny-listed program would simply
        // stop being checked whenever `&` was in the way.
        "background_exec" => Some(arg("command").to_string()),
        _ => None,
    }
}

/// The permission policy for one tool call: the session's own rules, preceded by allow
/// rules derived from its directory grants.
///
/// A grant is the sandbox counterpart of a rule. Without this, a directory the user
/// approved for `bash` would still be rejected for `write_file`, because the default
/// profile denies every absolute write before the generic allow rules are reached.
#[cfg(test)]
pub(crate) fn policy_for_session(session: &Session) -> Policy {
    policy_for_grants(session, &tools::sandbox::access_grants())
}

/// The permission policy for one session with an explicit directory grant snapshot.
///
/// A turn passes its own captured grants here so the policy is built from the same
/// list the sandbox will use, not from process-wide state another turn may replace.
/// An empty list means no grants, never a fallback to the ambient registry.
pub(crate) fn policy_for_grants(session: &Session, grants: &[AccessGrant]) -> Policy {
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
    // The order is forced by the profile's shape: it ends in a catch-all
    // `allow_read("**")` / `ask_command("*")`, so anything after it is unreachable,
    // which is why the project's *narrowing* rules must come before it.
    //
    // The vault and the grants stay ahead of everything so a repository, whose copy of
    // the file arrives with `git clone`, cannot re-open the credentials or widen a path
    // beyond what the user granted.
    let mut rules = Vec::new();
    // The credentials are denied ahead of the grants, not after them: approving the home
    // directory would otherwise hand `~/.agents/credential/` over along with it.
    let vault = permissions::vault_rules();
    rules.extend(vault.read);
    rules.extend(vault.write);
    for grant in grants {
        let path = grant.path.trim_end_matches('/').to_string();
        rules.push(Rule::allow_read(path.clone()));
        rules.push(Rule::allow_read(format!("{path}/**")));
        if grant.write {
            rules.push(Rule::allow_write(path.clone()));
            rules.push(Rule::allow_write(format!("{path}/**")));
        }
    }
    // 2. Project rules and approvals go after the vault, but before the profile's
    //    catch-all rules. This lets project denies narrow policy without allowing
    //    grants to reopen the protected credential directory.
    rules.extend(project_settings(session).rules());
    // A worker's attempt is its entire allowance: project approvals must not precede
    // its tool deny or restore grants from a different session.
    if !session.agent.starts_with("swarm-worker:") {
        rules.extend(project_approvals(session));
    }
    // 4. The profile itself.
    rules.extend(session.permissions.iter().cloned());
    Policy::new().with_rules(rules)
}

/// Rules approved through "allow for this project" during this process.
///
/// The file is the durable half — `record_allowance` writes it for the next session —
/// while this keeps the *current* turn from re-asking for something the user answered
/// moments ago. Re-reading the file would only take effect after the cache was dropped,
/// too late to stop a second prompt in the same batch.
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

/// The project settings file for one working directory, read once.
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

/// The directory grants that apply to one turn: the session's own, plus project-level
/// grants from `<cwd>/.agents/settings.json`.
///
/// `run_turn_inner` installs this in the sandbox registry at the start of every turn,
/// which is what makes `policy_for_session` add the matching path rules. Merging here
/// means a resumed session, a fresh one and a sub-agent in the same project all see the
/// same directories. `write` wins when a path appears twice, so a read answer can never
/// downgrade an earlier write grant.
pub(crate) fn turn_grants(session: &Session) -> Vec<AccessGrant> {
    merge_grants(&session.sandbox_grants, &user_approvals(session).access)
}

/// Merges two grant lists by path, widening `write` and preserving order.
pub(crate) fn merge_grants(session: &[AccessGrant], project: &[AccessGrant]) -> Vec<AccessGrant> {
    let mut grants: Vec<AccessGrant> = session
        .iter()
        .filter(|grant| !grant.network)
        .cloned()
        .collect();
    for grant in project.iter().filter(|grant| !grant.network) {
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

/// Loads the project settings file once per working directory.
fn settings_for(cwd: &str) -> (permissions::Settings, permissions::Settings) {
    let cache = settings_cache();
    if let Some(cached) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(cwd) {
        return (cached.project.clone(), cached.user.clone());
    }
    // Read outside the lock: the files touch the filesystem, and the cache must not be
    // held across I/O.
    let files = permissions::ProjectSettings::new(std::path::Path::new(cwd));
    let project = files.load_project();
    let user = project.clone();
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

/// The read-only directory grant implied by a `list_dir` call, or `None` when
/// its path is not an existing grantable directory. Invalid targets are left to
/// `list_dir` to report rather than prompting the user for impossible access.
pub(crate) fn access_grant_for_list_dir(args: &Value) -> Option<AccessGrant> {
    let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let canonical = std::fs::canonicalize(permissions::expand_tilde(path)).ok()?;
    if canonical == std::path::Path::new("/") || !canonical.is_dir() {
        return None;
    }
    Some(AccessGrant::read(canonical.to_string_lossy().to_string()))
}

/// True when a `list_dir` call is a request for read access to a directory the session
/// does not already have.
///
/// A `list_dir` on something outside the launch directory is how a model asks for a read
/// grant: the default profile denies those paths, and this turns that denial into a
/// question the user can answer. What it must *not* do is ask about a directory the
/// session's rules already allow — the launch directory, the user's project grants, `/tmp`
/// — because that put an approval pane in front of the first `list_dir` of nearly every
/// session, asking the user to approve reading the project they had just launched the
/// harness in.
#[cfg(test)]
pub(crate) fn list_dir_needs_access(session: &Session, args: &Value) -> bool {
    list_dir_needs_access_with_grants(session, args, &tools::sandbox::access_grants())
}

/// [`list_dir_needs_access`] against an explicit grant snapshot from the turn.
pub(crate) fn list_dir_needs_access_with_grants(
    session: &Session,
    args: &Value,
    grants: &[AccessGrant],
) -> bool {
    let Some(grant) = access_grant_for_list_dir(args) else {
        // Not a directory that could be granted (a file, `/`, a missing path): the tool
        // reports that itself, and a prompt would ask for access that cannot help.
        return false;
    };
    // `/tmp` is part of the default profile, so a grant for it would only be noise.
    if grant.path == "/tmp" || grant.path.starts_with("/tmp/") {
        return false;
    }
    if grants.iter().any(|existing| existing.covers(&grant)) {
        return false;
    }
    policy_for_grants(session, grants)
        .allows(&Action::read_file(&grant.path))
        .unwrap_or(Verdict::Denied)
        != Verdict::Allowed
}

/// Adds or widens `grant` in `grants`, the same merge rule the sandbox registry uses.
pub(crate) fn widen_grant(grants: &mut Vec<AccessGrant>, grant: &AccessGrant) {
    if grant.network {
        return;
    }
    match grants
        .iter_mut()
        .find(|existing| existing.path == grant.path)
    {
        Some(existing) => existing.write |= grant.write,
        None => grants.push(grant.clone()),
    }
}

/// The result written for a tool call that a cancelled turn does not run.
///
/// Every tool call the model made gets a result row, because an unanswered tool call
/// leaves the store in a half-written state. Pure so it can be tested without a server.
pub(crate) fn cancellation_result(tool_name: &str) -> String {
    format!("[tool error: {tool_name}] cancelled before this tool ran")
}

/// Appended to every refusal so the model cannot mistake a decision for a transient
/// error and spend a request discovering it is still refused.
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
/// `bash ls` and a session without the `bash` tool at all both end up as "permission
/// denied: command ls", and a single "shell commands are denied" sentence is false in a
/// session where `cd`, `echo` and `cargo` are allowlisted — and it points the model at
/// `list_dir` when the built-in read tools may be denied too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DenialCause<'a> {
    /// The tool axis refused the tool itself, so nothing about this tool works.
    Tool,
    /// The tool is allowed; a program inside its command line was not.
    Programs(&'a [String]),
    /// The tool is allowed but the path it touches is not.
    Path,
    /// Anything else: a URL or a todo target.
    Target,
}

/// The result written for a tool call the policy refused, with the shell hint added
/// when `bash` itself is what was refused.
///
/// A denial is a *decision*, not a failure: the same call cannot succeed later in the
/// turn, because the rules it was judged against cannot change (see `denied_tools` in
/// `inner.rs`). "permission denied: bash ls" looks transient, so a model retried it —
/// and one delegation spent four paid requests in three seconds re-issuing a denied
/// `ls` before the burst tripped the provider's rate limit.
pub(crate) fn denied_result(tool_name: &str, reason: &str, cause: DenialCause<'_>) -> String {
    let mut text = refused_result(tool_name, reason);
    if tool_name != "bash" {
        if cause == DenialCause::Path {
            // The default profile denies absolute paths outside the launch directory and
            // /tmp. No automatic access request is available for other denied paths.
            if tool_name == "list_dir" && !reason.contains("/.agents/credential") {
                text.push_str("\nThis directory is outside the paths available to this session.");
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
                 find_files for reading, and str_replace or write_file for editing. If a required \
                 file is outside the launch directory and /tmp, ask the user to grant access to \
                 its directory before retrying.",
                names.join(", ")
            ));
        }
        _ => {}
    }
    text
}
