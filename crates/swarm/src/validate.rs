//! The rules a proposal must pass before the coordinator stores it.
//!
//! Every check pushes a [`Rejection`] and the walk continues, because the orchestrator
//! gets one turn to fix a plan and needs the whole list: refusing at the first fault
//! would spend a model request per typo. Each rejection carries a stable `code` (for
//! tests and for the orchestrator to reason about) and an audit sentence naming the
//! task, so a refused run leaves a diagnosable event rather than "invalid plan".

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use crate::budget::Budget;
use crate::candidates::Candidates;
use crate::limits::Limits;
use crate::plan::{Capability, ProposedPlan, ProposedTask, WorkspaceMode};

/// What the coordinator knows when it judges a proposal.
#[derive(Debug, Clone)]
pub struct Context {
    pub limits: Limits,
    pub candidates: Candidates,
    /// The project root. A `workspace` path in a proposal resolves against it.
    pub root: PathBuf,
    /// Whether this build may start a worker that can write.
    ///
    /// `false` today, and not a preference: isolated writable workspaces are Slice F,
    /// so a `repo_write` task or an isolated worktree would promise isolation that the
    /// runtime cannot enforce. The knob exists so Slice F flips one value instead of
    /// editing the validator, and the refusal is the fail-closed default.
    pub allow_writes: bool,
}

impl Context {
    /// A context that can approve read-only work in `root` and nothing else.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            limits: Limits::default(),
            candidates: Candidates::default(),
            root: root.into(),
            allow_writes: false,
        }
    }
}

/// One reason a proposal was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// Stable machine-readable cause, e.g. `cyclic-plan`.
    pub code: &'static str,
    /// What exactly is wrong, naming the task where it applies.
    pub detail: String,
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.code, self.detail)
    }
}

/// Every reason a proposal was refused.
///
/// A `Vec` rather than a set: the order is the order the checks ran, so the audit
/// line is reproducible and a test can assert on it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Refused {
    pub reasons: Vec<Rejection>,
}

impl Refused {
    pub fn one(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            reasons: vec![Rejection {
                code,
                detail: detail.into(),
            }],
        }
    }

    fn push(&mut self, code: &'static str, detail: impl Into<String>) {
        self.reasons.push(Rejection {
            code,
            detail: detail.into(),
        });
    }

    /// Whether any reason carries this code.
    pub fn has(&self, code: &str) -> bool {
        self.reasons.iter().any(|reason| reason.code == code)
    }

    /// Every code, in check order.
    pub fn codes(&self) -> Vec<&'static str> {
        self.reasons.iter().map(|reason| reason.code).collect()
    }

    /// One line for the run's event log and for the orchestrator's next turn.
    pub fn audit(&self) -> String {
        let reasons: Vec<String> = self.reasons.iter().map(Rejection::to_string).collect();
        format!("refused plan: {}", reasons.join("; "))
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.audit())
    }
}

impl std::error::Error for Refused {}

/// A task the coordinator accepted, with the identities it assigned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedTask {
    /// Run-local id, `t1` for the plan's first task. The coordinator assigns it, so a
    /// proposal cannot collide with another run's ids.
    pub id: String,
    /// The task's 0-based position in the *proposal*, kept because the id and the
    /// execution order are both derived from it and a reader needs to map back.
    pub index: usize,
    pub title: String,
    pub brief: String,
    pub role: String,
    pub agent: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// Accepted ids of the tasks this one waits for.
    pub depends_on: Vec<String>,
    pub workspace_mode: WorkspaceMode,
    pub capability: Capability,
    /// The checked write scopes, relative to the project root.
    pub write_scopes: Vec<String>,
    /// Whether the task must run with nothing else running.
    pub exclusive: bool,
    /// Resolved absolute path, present only for an isolated worktree.
    pub workspace: Option<PathBuf>,
    pub acceptance: Vec<String>,
    pub budget: Budget,
}

/// A plan the coordinator may persist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedPlan {
    /// Tasks in execution order (every dependency before its dependants), which is
    /// stable and stays close to the proposal's own reading order. A caller that
    /// needs the proposal's order reads [`AcceptedTask::index`].
    pub tasks: Vec<AcceptedTask>,
}

impl AcceptedPlan {
    /// The summed request budget, so the coordinator can pre-check the run total
    /// against a spend cap without walking the tasks itself.
    pub fn total_requests(&self) -> u64 {
        self.tasks
            .iter()
            .fold(0, |total, task| total + u64::from(task.budget.requests))
    }
}

/// Parse a proposal, refusing anything this build does not understand.
///
/// Separate from [`validate_plan`] because a malformed payload never becomes a
/// `ProposedPlan`: the orchestrator's tool call may carry JSON that is not even the
/// right shape, and "I could not read that" is a different answer from "I read it and
/// it is wrong".
pub fn parse_plan(json: &str) -> Result<ProposedPlan, Refused> {
    serde_json::from_str(json).map_err(|error| {
        Refused::one(
            "malformed-plan",
            format!("the plan could not be read: {error}"),
        )
    })
}

fn task_id(index: usize) -> String {
    format!("t{}", index + 1)
}

/// Judge a proposal, collecting every fault.
pub fn validate_plan(plan: &ProposedPlan, context: &Context) -> Result<AcceptedPlan, Refused> {
    let mut refused = Refused::default();
    let limits = &context.limits;
    let proposed = plan.tasks.as_slice();

    if proposed.is_empty() {
        refused.push("empty-plan", "no tasks were proposed");
    }
    if proposed.len() > limits.max_tasks {
        refused.push(
            "too-many-tasks",
            format!(
                "{} task(s) proposed, at most {} allowed",
                proposed.len(),
                limits.max_tasks
            ),
        );
    }

    // Dependencies as a graph. Out-of-range and self references are refused *and*
    // dropped, so the cycle walk can never index out of bounds on a hostile plan.
    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); proposed.len()];
    let mut titles: BTreeMap<String, usize> = BTreeMap::new();
    let mut judged: Vec<Option<AcceptedTask>> = Vec::with_capacity(proposed.len());

    for (index, task) in proposed.iter().enumerate() {
        let id = task_id(index);
        let mut faulty = false;
        let mut reject = |refused: &mut Refused, code: &'static str, detail: String| {
            faulty = true;
            refused.push(code, detail);
        };

        let title = task.title.trim();
        if title.is_empty() {
            reject(
                &mut refused,
                "bad-title",
                format!("{id} has an empty title"),
            );
        } else if title.chars().count() > limits.max_title_chars {
            reject(
                &mut refused,
                "bad-title",
                format!(
                    "{id} has a {}-character title, at most {} allowed",
                    title.chars().count(),
                    limits.max_title_chars
                ),
            );
        }
        let key = title.to_lowercase();
        if let Some(first) = titles.insert(key, index) {
            if first != index {
                reject(
                    &mut refused,
                    "duplicate-title",
                    format!("{id} repeats the title of {}", task_id(first)),
                );
            }
        }

        let brief = task.brief.trim();
        if brief.is_empty() {
            reject(
                &mut refused,
                "bad-brief",
                format!("{id} has an empty brief"),
            );
        } else if brief.chars().count() > limits.max_brief_chars {
            reject(
                &mut refused,
                "bad-brief",
                format!(
                    "{id} has a {}-character brief, at most {} allowed",
                    brief.chars().count(),
                    limits.max_brief_chars
                ),
            );
        }

        if task.acceptance.is_empty() {
            reject(
                &mut refused,
                "missing-acceptance",
                format!("{id} states no acceptance criterion, so nothing can verify it"),
            );
        } else if task.acceptance.len() > limits.max_acceptance {
            reject(
                &mut refused,
                "too-many-acceptance",
                format!(
                    "{id} lists {} acceptance criteria, at most {} allowed",
                    task.acceptance.len(),
                    limits.max_acceptance
                ),
            );
        }
        for criterion in &task.acceptance {
            if criterion.trim().is_empty() {
                reject(
                    &mut refused,
                    "empty-acceptance",
                    format!("{id} lists an empty acceptance criterion"),
                );
            }
        }

        let mut seen: BTreeSet<usize> = BTreeSet::new();
        for dependency in &task.depends_on {
            if *dependency >= proposed.len() {
                reject(
                    &mut refused,
                    "unknown-dependency",
                    format!(
                        "{id} depends on task index {dependency}, but the plan has {} task(s)",
                        proposed.len()
                    ),
                );
                continue;
            }
            if *dependency == index {
                reject(
                    &mut refused,
                    "self-dependency",
                    format!("{id} depends on itself"),
                );
                continue;
            }
            // A repeated dependency is a set, not a multiplicity: deduped silently.
            if seen.insert(*dependency) {
                edges[index].push(*dependency);
            }
        }

        // A role is a label and grants nothing (§2), so only its shape is checked: a
        // user-defined role is legitimate, and a role that could grant a capability
        // would be the escalation the architecture forbids.
        let role = task.role.as_deref().map(str::trim).unwrap_or("worker");
        if !is_label(role) {
            reject(
                &mut refused,
                "bad-role",
                format!("{id} has role {role:?}, which is not a 1-32 character label"),
            );
        }

        if let Some(agent) = task.agent.as_deref().map(str::trim) {
            if let Err(error) = agents::validate_name(agent) {
                reject(
                    &mut refused,
                    "bad-agent",
                    format!("{id} names agent {agent:?}: {error}"),
                );
            } else if !context.candidates.knows_agent(agent) {
                let known = if context.candidates.agents.is_empty() {
                    "none are installed".to_string()
                } else {
                    context.candidates.agents.join(", ")
                };
                reject(
                    &mut refused,
                    "unknown-agent",
                    format!("{id} names agent {agent:?}, which is not installed ({known})"),
                );
            }
        }

        let provider = task.provider.as_deref().map(str::trim);
        let model = task.model.as_deref().map(str::trim);
        if model.is_some() && provider.is_none() {
            reject(
                &mut refused,
                "model-without-provider",
                format!(
                    "{id} names a model but no provider, so its endpoint and dialect are unknown"
                ),
            );
        }
        if let Some(provider) = provider {
            if provider.is_empty() {
                reject(
                    &mut refused,
                    "unknown-provider",
                    format!("{id} names an empty provider"),
                );
            } else if !context.candidates.knows_provider(provider) {
                let known = if context.candidates.providers.is_empty() {
                    "none are configured".to_string()
                } else {
                    context.candidates.providers.join(", ")
                };
                reject(
                    &mut refused,
                    "unknown-provider",
                    format!("{id} names provider {provider:?}, which has no credential ({known})"),
                );
            }
        }
        if model.is_some_and(|model| model.is_empty()) {
            reject(
                &mut refused,
                "unknown-model",
                format!("{id} names an empty model"),
            );
        } else if let (Some(provider), Some(model)) = (provider, model) {
            // Only checkable when the provider is one the machine has: an unknown
            // provider already has its own rejection above, and a second one for the
            // model would be noise the orchestrator cannot act on.
            if context.candidates.knows_provider(provider)
                && !context.candidates.knows_model(provider, model)
            {
                let known = context.candidates.models_for(provider);
                reject(
                    &mut refused,
                    "unknown-model",
                    format!(
                        "{id} names model {model:?}, which provider {provider:?} does not record \
                         ({})",
                        if known.is_empty() {
                            "no models recorded".to_string()
                        } else {
                            known.join(", ")
                        }
                    ),
                );
            }
        }

        if task.capability_profile.writes() && !context.allow_writes {
            reject(
                &mut refused,
                "write-not-enabled",
                format!("{id} asks to edit files (`repo_write`), which this run does not allow"),
            );
        }
        // One value, two surfaces: the compile here is the same one the runtime
        // performs, so a plan cannot pass with scopes that a worker then fails to
        // mount. It also refuses an empty scope list for `repo_write`.
        let mut scopes: Vec<String> = Vec::new();
        if context.allow_writes {
            match crate::scope::compile(task.capability_profile, &task.write_scopes, &context.root)
            {
                Ok(compiled) => {
                    scopes = compiled.scopes.iter().map(|s| s.pattern.clone()).collect();
                }
                Err(error) => reject(&mut refused, error.code, format!("{id} {}", error.detail)),
            }
        }
        if task.workspace_mode == WorkspaceMode::IsolatedWorktree {
            reject(
                &mut refused,
                "workspace-not-enabled",
                format!("{id} asks for an isolated worktree, which this build does not create"),
            );
        }

        let mut workspace = None;
        match task.workspace.as_deref().map(str::trim) {
            None => {}
            Some(path) if task.workspace_mode != WorkspaceMode::IsolatedWorktree => reject(
                &mut refused,
                "unexpected-workspace",
                format!(
                    "{id} names workspace {path:?} but its mode is {}; a shared read-only task \
                     has no workspace of its own",
                    task.workspace_mode
                ),
            ),
            Some(path) => match resolve_workspace(path, &context.root) {
                Ok(resolved) => workspace = Some(resolved),
                Err(rejection) => reject(
                    &mut refused,
                    rejection.code,
                    format!("{id} {}", rejection.detail),
                ),
            },
        }

        if task.budget.requests == 0 {
            reject(
                &mut refused,
                "zero-budget",
                format!("{id} allows no model request, so it cannot do anything"),
            );
        }
        if task.budget.requests > limits.max_requests_per_task {
            reject(
                &mut refused,
                "task-over-budget",
                format!(
                    "{id} asks for {} model request(s), at most {} per task",
                    task.budget.requests, limits.max_requests_per_task
                ),
            );
        }
        if task.budget.wall_seconds > limits.max_wall_seconds_per_task {
            reject(
                &mut refused,
                "task-over-budget",
                format!(
                    "{id} asks for {}s, at most {}s per task",
                    task.budget.wall_seconds, limits.max_wall_seconds_per_task
                ),
            );
        }
        if task.budget.tool_calls > limits.max_tool_calls_total {
            reject(
                &mut refused,
                "task-over-budget",
                format!(
                    "{id} asks for {} tool call(s), more than the whole run's {}",
                    task.budget.tool_calls, limits.max_tool_calls_total
                ),
            );
        }

        judged.push(if faulty {
            None
        } else {
            Some(AcceptedTask {
                id,
                index,
                title: title.to_string(),
                brief: brief.to_string(),
                role: role.to_string(),
                agent: task.agent.as_deref().map(str::trim).map(str::to_string),
                provider: provider.map(str::to_string),
                model: model.map(str::to_string),
                depends_on: edges[index].iter().map(|dep| task_id(*dep)).collect(),
                workspace_mode: task.workspace_mode,
                capability: task.capability_profile,
                write_scopes: scopes,
                exclusive: task.exclusive,
                workspace,
                acceptance: task
                    .acceptance
                    .iter()
                    .map(|item| item.trim().to_string())
                    .collect(),
                budget: task.budget,
            })
        });
    }

    // Conflicts are checked once the dependency graph is complete: the per-task
    // walk above cannot see a later task's edges yet, and a false refusal would
    // spend one of the run's few plan rounds on a plan that was already sound.
    check_scope_conflicts(&proposed, &edges, &mut refused);

    if let Some(cycle) = find_cycle(&edges) {
        refused.push(
            "cyclic-plan",
            cycle
                .iter()
                .map(|index| task_id(*index))
                .collect::<Vec<_>>()
                .join(" -> "),
        );
    }

    // Run totals are summed from the *proposal*, not from the tasks that passed, so a
    // single faulty task cannot hide an over-budget plan behind its own refusal. u64
    // because `u32::sum` overflows (and panics in debug) on a hostile plan.
    let total_requests = sum(proposed.iter().map(|task| task.budget.requests));
    let total_tool_calls = sum(proposed.iter().map(|task| task.budget.tool_calls));
    let total_seconds = sum(proposed.iter().map(|task| task.budget.wall_seconds));
    if total_requests > u64::from(limits.max_requests_total) {
        refused.push(
            "run-over-budget",
            format!(
                "the plan asks for {total_requests} model request(s); the run allows {}",
                limits.max_requests_total
            ),
        );
    }
    if total_tool_calls > u64::from(limits.max_tool_calls_total) {
        refused.push(
            "run-over-budget",
            format!(
                "the plan asks for {total_tool_calls} tool call(s); the run allows {}",
                limits.max_tool_calls_total
            ),
        );
    }
    if total_seconds > u64::from(limits.max_run_seconds) {
        refused.push(
            "run-over-budget",
            format!(
                "the plan asks for {total_seconds}s of worker time; the run allows {}s",
                limits.max_run_seconds
            ),
        );
    }

    if !refused.reasons.is_empty() {
        return Err(refused);
    }

    // Every task is present: the walk above pushed `Some` for each, since `None` implies
    // at least one reason and refusals returned already.
    let mut slots: Vec<Option<AcceptedTask>> = judged;
    let tasks = execution_order(&edges)
        .into_iter()
        .filter_map(|index| slots[index].take())
        .collect();
    Ok(AcceptedPlan { tasks })
}

/// Two writers of one subtree are refused unless one waits for the other.
///
/// A dependency is the ordering that makes an overlap safe: a docs task that runs
/// after the builders may legitimately write `docs/**` beside them. Sorting that
/// out at runtime would need a lock this slice does not have, so the plan is where
/// it is decided — statically, with both task ids in the audit line.
fn check_scope_conflicts(proposed: &[ProposedTask], edges: &[Vec<usize>], refused: &mut Refused) {
    for left in 0..proposed.len() {
        if proposed[left].capability_profile != Capability::RepoWrite {
            continue;
        }
        for right in (left + 1)..proposed.len() {
            if proposed[right].capability_profile != Capability::RepoWrite {
                continue;
            }
            if has_path(edges, left, right) || has_path(edges, right, left) {
                continue;
            }
            for mine in &proposed[left].write_scopes {
                for theirs in &proposed[right].write_scopes {
                    if let Some(shared) = crate::scope::overlap(mine, theirs) {
                        refused.push(
                            "conflicting-write-scope",
                            format!(
                                "{} and {} both write {shared} with no dependency between them",
                                task_id(left),
                                task_id(right)
                            ),
                        );
                    }
                }
            }
        }
    }
}

/// Whether `to` is reachable from `from` in the dependency graph.
fn has_path(edges: &[Vec<usize>], from: usize, to: usize) -> bool {
    let mut seen = vec![false; edges.len()];
    let mut stack = vec![from];
    while let Some(node) = stack.pop() {
        if node == to {
            return true;
        }
        if std::mem::replace(&mut seen[node], true) {
            continue;
        }
        stack.extend(edges[node].iter().copied());
    }
    false
}

fn sum(values: impl Iterator<Item = u32>) -> u64 {
    values.fold(0, |total, value| total + u64::from(value))
}

/// A `1..=32` character label: ASCII letters, digits, `-` and `_`.
fn is_label(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= 32
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// Resolve a proposal's workspace path against the project root.
///
/// `..` is refused rather than normalised: the worktree may not exist yet, so a
/// canonical path is unavailable and `a/b/../c` is a request to reach a place the
/// caller cannot see. Refusing the component is the fail-closed reading.
fn resolve_workspace(path: &str, root: &Path) -> Result<PathBuf, Rejection> {
    if path.is_empty() {
        return Err(Rejection {
            code: "bad-workspace",
            detail: "names an empty workspace path".to_string(),
        });
    }
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        return Err(Rejection {
            code: "absolute-workspace",
            detail: format!(
                "names workspace {path:?}, which is absolute; it must be relative to the project root"
            ),
        });
    }
    if candidate.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(Rejection {
            code: "workspace-escape",
            detail: format!("names workspace {path:?}, which escapes the project root"),
        });
    }
    let joined = root.join(candidate);
    if !joined.starts_with(root) {
        return Err(Rejection {
            code: "workspace-escape",
            detail: format!("names workspace {path:?}, which escapes the project root"),
        });
    }
    Ok(joined)
}

/// The first cycle as a closed path (`t1 -> t2 -> t1`), if the graph has one.
///
/// An explicit stack rather than recursion: a proposed plan is model output, and a
/// validator that can be made to overflow the stack is a validator that can be made
/// to crash the harness.
fn find_cycle(edges: &[Vec<usize>]) -> Option<Vec<usize>> {
    const UNSEEN: u8 = 0;
    const OPEN: u8 = 1;
    const DONE: u8 = 2;
    let mut colour = vec![UNSEEN; edges.len()];
    for start in 0..edges.len() {
        if colour[start] != UNSEEN {
            continue;
        }
        colour[start] = OPEN;
        let mut path = vec![start];
        let mut stack = vec![(start, 0usize)];
        while let Some(&(node, next)) = stack.last() {
            if next < edges[node].len() {
                let child = edges[node][next];
                stack.last_mut().expect("stack is non-empty").1 += 1;
                match colour[child] {
                    UNSEEN => {
                        colour[child] = OPEN;
                        path.push(child);
                        stack.push((child, 0));
                    }
                    OPEN => {
                        let at = path
                            .iter()
                            .position(|index| *index == child)
                            .expect("an OPEN node is on the path");
                        let mut cycle = path[at..].to_vec();
                        cycle.push(child);
                        return Some(cycle);
                    }
                    _ => {}
                }
            } else {
                colour[node] = DONE;
                path.pop();
                stack.pop();
            }
        }
    }
    None
}

/// Every task after the tasks it depends on, breaking ties by proposal index.
///
/// Lowest-index-first keeps the order reproducible and close to how the plan reads; a
/// plan with no dependencies therefore keeps the order the orchestrator proposed.
fn execution_order(edges: &[Vec<usize>]) -> Vec<usize> {
    let mut done = vec![false; edges.len()];
    let mut order = Vec::with_capacity(edges.len());
    while order.len() < edges.len() {
        let next = (0..edges.len())
            .find(|index| !done[*index] && edges[*index].iter().all(|dep| done[*dep]));
        match next {
            Some(index) => {
                done[index] = true;
                order.push(index);
            }
            // Unreachable after `find_cycle` passed; stopping beats looping forever.
            None => break,
        }
    }
    order
}
