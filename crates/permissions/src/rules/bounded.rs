//! One rule set bounded by another: the composition a delegated child runs under.
//!
//! Two callers need it and neither may invent its own: a sub-agent names a persona,
//! and a swarm worker names the agent its task carries. Both add an installed
//! profile's rules to a session that is already restricted, and both must do it
//! without letting the profile widen the session that delegated the work.

use super::{
    Action, ActionKind, Decision, Policy, Rule, Verdict, home_dir, scoped_path_rules,
    skill_read_rules,
};

/// The rules a child runs under: the agent's own, bounded by the parent's.
///
/// Three cases, and the middle one is the point:
///
/// - The parent has **no** rules: it is unrestricted, so the agent's rules are
///   used as they are. (Schedules and tests create sessions this way.)
/// - The parent **is** restricted: its deny rules are re-applied at the front, so
///   naming an agent cannot widen the session. Only denies are carried over: the
///   agent's own list already decides what it may do, and inheriting the parent's
///   allows would hand a read-only explorer a writer's permissions.
/// - The parent is restricted and the agent has **no** rules: an empty list means
///   *unrestricted* to `chat::run_turn`, so the parent's rules are used instead of
///   leaving the child open.
///
/// The allows that *are* re-applied are the absolute spelling of the launch
/// directory and `/tmp`, plus read access to `<home>/.agents/skills/**` — and only
/// where the parent itself permits them. The default profile expresses the path
/// grant as a `deny_read("/**")`/`allow_read(cwd)` pair; carrying the deny but not
/// its allow would refuse `write_file /repo/src/main.rs` to a child whose agent
/// allows it, even though the child shares the parent's cwd and `bash` sandbox.
/// Skills ride the same mechanism for the same reason: they live outside the
/// launch directory, so inheriting only the blanket deny would let a child see a
/// skill named in its task and be unable to read it — the specific gap this
/// closes. Probing the parent's own policy keeps either from widening a parent
/// that denies those paths deliberately.
pub fn bounded_rules(parent: &[Rule], agent: &[Rule], cwd: &str) -> Vec<Rule> {
    if parent.is_empty() {
        return agent.to_vec();
    }
    if agent.is_empty() {
        return parent.to_vec();
    }

    let parent_policy = Policy::new().with_rules(parent.to_vec());
    // `scoped_path_rules` spells the launch directory absolutely. The child
    // shares the parent's cwd, so it must also accept the *relative* spelling:
    // glob matching is textual, so with only `/abs/**` inherited a call like
    // `read_file("doc/subagents.md")` matched nothing and fell through to
    // deny-by-default, and a sub-agent had to be told absolute paths to do
    // anything. `/tmp` stays absolute-only because no relative path can reach it.
    //
    // The installed-skills grant is added *after* `with_relative_scope`, on
    // purpose. That helper gives every `/<abs>/**` rule a relative `**` twin so a
    // child can name project files the way a model naturally does. Skills are
    // absolute by nature and have no relative spelling, so a twin would add the
    // blanket `**` allow for no benefit — and that is the one pattern whose
    // placement has to be reasoned about. Adding it here, after the twin pass,
    // means it is a single absolute read rule and gives the child no relative
    // reach at all.
    let scope = scoped_path_rules(cwd);
    let read_scope = with_relative_scope(scope.read);
    let write_scope = with_relative_scope(scope.write);
    // Read only: a skill is an input, so it never joins `write_scope`.
    let read_scope = read_scope
        .into_iter()
        .chain(skill_read_rules(&home_dir()))
        .filter(|rule| parent_permits(&parent_policy, ActionKind::ReadFile, &rule.pattern))
        .collect();
    let write_scope: Vec<Rule> = write_scope
        .into_iter()
        .filter(|rule| parent_permits(&parent_policy, ActionKind::WriteFile, &rule.pattern))
        .collect();
    let mut read_scope = Some(read_scope);
    let mut write_scope = Some(write_scope);

    let mut rules = Vec::new();
    for rule in parent.iter().filter(|rule| rule.decision == Decision::Deny) {
        // The blanket `/**` deny is the scoping half of the parent's path grant.
        // Put the absolute spelling of what the parent actually permits in front
        // of it, so the inherited deny cannot subtract a capability the parent
        // had (and the agent may rely on); the relative spelling goes just
        // behind it, with the reasons given at `rules.extend(relative)`.
        if rule.pattern == "/**" {
            let scope = match rule.kind {
                ActionKind::ReadFile => read_scope.take().unwrap_or_default(),
                ActionKind::WriteFile => write_scope.take().unwrap_or_default(),
                _ => Vec::new(),
            };
            let (absolute, relative): (Vec<Rule>, Vec<Rule>) = scope
                .into_iter()
                .partition(|rule| rule.pattern.starts_with('/'));
            rules.extend(absolute);
            rules.push(rule.clone());
            // The relative spelling goes *after* the blanket deny, never before
            // it: `**` also matches an absolute path, so putting it in front
            // would hand the child `/etc/passwd`. Behind the deny, `/etc/...`
            // is stopped by that rule first, while a relative path — which
            // cannot match a pattern that starts with `/` — reaches it.
            rules.extend(relative);
            continue;
        }
        rules.push(rule.clone());
    }
    rules.extend(agent.iter().cloned());
    rules
}

/// Adds the project-relative spelling of a scope's rules.
///
/// `scoped_path_rules` returns the absolute launch directory and `/tmp`. The
/// child runs in the same cwd, so `src/main.rs` and `/abs/cwd/src/main.rs` name
/// the same file; only the absolute form used to be inherited, which denied
/// every relative path the model naturally writes. Only the project root is
/// duplicated: `/tmp` is unreachable relatively, and duplicating it would add a
/// rule that can never match.
///
/// The relative allow cannot become an escape: the inherited `**/..` denies
/// come before the scopes, so `../x` never reaches these rules.
fn with_relative_scope(rules: Vec<Rule>) -> Vec<Rule> {
    // Only the project scope (the `/<cwd>/` subtree) gets a relative twin; the
    // `/tmp` entries are left alone.
    let mut out = Vec::with_capacity(rules.len() + 3);
    for rule in rules {
        let subtree = rule.pattern.ends_with("/**") && rule.pattern != "/**";
        out.push(rule.clone());
        if subtree {
            out.push(Rule::new(rule.kind, "**", rule.decision));
        }
    }
    out
}

/// Whether the parent's policy allows a scoped rule's pattern, probed with a
/// concrete path under it. `cwd`-absolute and `/tmp` are the only patterns this
/// is asked about.
fn parent_permits(policy: &Policy, kind: ActionKind, pattern: &str) -> bool {
    let target = match pattern.strip_suffix("/**") {
        Some(prefix) => format!("{prefix}/probe"),
        None => pattern.to_string(),
    };
    let action = Action { kind, target };
    policy
        .allows(&action)
        .map(|verdict| verdict == Verdict::Allowed)
        .unwrap_or(false)
}
