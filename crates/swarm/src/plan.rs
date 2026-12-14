//! The JSON shape an orchestrator proposes (§4, "Task plan schema").
//!
//! Parsing is strict: `deny_unknown_fields` on every struct. §4 requires that unknown
//! fields are rejected for control messages rather than silently interpreted, and the
//! failure mode this prevents is specific — an orchestrator that adds a plausible
//! `"writes": true` or `"parallel": true` would otherwise be accepted with the field
//! ignored, so the plan it thinks it submitted is not the plan that runs.

use serde::Deserialize;

use crate::budget::Budget;

/// A whole plan proposal.
///
/// There is deliberately no plan-level id, title or budget: the coordinator assigns
/// the run's identity, and the run budget is a hard [`crate::Limits`] value, not
/// something the model proposes.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedPlan {
    pub tasks: Vec<ProposedTask>,
}

/// One task in a proposal.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedTask {
    /// Human handle, unique within the plan, used in digests and the audit trail.
    pub title: String,
    /// The task as a self-contained instruction: what to find or produce, and what
    /// the answer must look like. The worker sees no other conversation.
    pub brief: String,
    /// A label such as `explorer`, `builder` or `reviewer`. **A role grants nothing**:
    /// the worker's permissions come from its agent and the run's policy, never from
    /// this word, so it is a free-form label bounded only by shape.
    #[serde(default)]
    pub role: Option<String>,
    /// Installed agent to run as, whose persona and rules bound the worker.
    #[serde(default)]
    pub agent: Option<String>,
    /// Saved provider for this worker. `None` means the coordinator resolves one.
    #[serde(default)]
    pub provider: Option<String>,
    /// Model for this worker. Requires `provider`, because a model id alone does not
    /// identify an endpoint and dialect.
    #[serde(default)]
    pub model: Option<String>,
    /// Indices into this plan's own `tasks`, oldest first. The coordinator assigns
    /// the ids (`t1`, `t2`, …), so a proposal cannot invent an id that collides with
    /// another run's.
    #[serde(default)]
    pub depends_on: Vec<usize>,
    #[serde(default)]
    pub workspace_mode: WorkspaceMode,
    #[serde(default)]
    pub capability_profile: Capability,
    /// Where a `repo_write` task may write, relative to the project root.
    ///
    /// Empty with [`Capability::RepoWrite`] is a refusal, not "everywhere": the
    /// scope list is the task's whole write capacity, and an empty one is a plan
    /// that never said what it would touch. See `crate::scope`.
    #[serde(default)]
    pub write_scopes: Vec<String>,
    /// Whether this task must run alone (a build or a test suite).
    ///
    /// Plan-level rather than per command: two `cargo test` runs share one `target/`
    /// and one lock, so "exclusive" is the task's property, and the scheduler owns
    /// the marker.
    #[serde(default)]
    pub exclusive: bool,
    /// How a reviewer will know the task is done. At least one is required: a task
    /// with no stated outcome can only be "completed" by the worker's own opinion,
    /// which is the one judgement a swarm must not take on trust.
    #[serde(default)]
    pub acceptance: Vec<String>,
    /// Where an isolated worker's checkout lives, relative to the project root. Only
    /// meaningful with [`WorkspaceMode::IsolatedWorktree`].
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub budget: Budget,
}

/// Which working tree a worker may touch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMode {
    /// The project's own checkout, read-only. The only mode Slice B can run: one
    /// shared tree plus concurrent writers is precisely what §8 forbids.
    #[default]
    SharedReadonly,
    /// A managed worktree of the project. Refused until Slice F implements creation,
    /// path-bound tools and cleanup — accepting the plan would promise isolation the
    /// runtime does not provide.
    IsolatedWorktree,
}

impl std::fmt::Display for WorkspaceMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::SharedReadonly => "shared_readonly",
            Self::IsolatedWorktree => "isolated_worktree",
        })
    }
}

/// What a worker is allowed to do, independently of its role label.
///
/// This is the axis that matters: `capability_profile` decides the tool set and
/// whether the run may start at all, while `role` is only a name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Read the project, run read-only commands, no edits.
    #[default]
    RepoReadonly,
    /// Read and edit the project. Refused until isolated workspaces exist.
    RepoWrite,
    /// Network research only, no local files or shell.
    WebReadonly,
    /// No tools at all: a question answered from the brief alone.
    #[serde(rename = "none")]
    NoTools,
}

impl std::fmt::Display for Capability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::RepoReadonly => "repo_readonly",
            Self::RepoWrite => "repo_write",
            Self::WebReadonly => "web_readonly",
            Self::NoTools => "none",
        })
    }
}

impl Capability {
    /// Whether this profile can change the project.
    pub fn writes(self) -> bool {
        matches!(self, Self::RepoWrite)
    }
}

impl std::str::FromStr for Capability {
    type Err = anyhow::Error;

    /// Parses the stored spelling. The scheduler reads it back from the task row, so
    /// an unknown value is an error rather than a silent default: a task whose
    /// capability this build cannot name must not run with more than it was given.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(match value {
            "repo_readonly" => Self::RepoReadonly,
            "repo_write" => Self::RepoWrite,
            "web_readonly" => Self::WebReadonly,
            "none" => Self::NoTools,
            other => anyhow::bail!("unknown capability {other:?}"),
        })
    }
}
