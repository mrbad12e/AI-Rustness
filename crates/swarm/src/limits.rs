//! The run-level ceilings a proposal is measured against.

/// Hard limits for one run.
///
/// These are *code* limits, not prompt text: the orchestrator is told them so it can
/// plan within them, but nothing it says changes them. They exist because the
/// measured failure mode (see `docs/swarm.md`) is a worker that spends its whole
/// allowance on a loop — a plan-level ceiling is the only place to stop that before
/// it starts, since a task's own budget is proposed by the model being bounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Tasks one plan may contain.
    pub max_tasks: usize,
    /// Batches: how many plans this run may propose before it must finish.
    pub max_plans: u32,
    /// Model requests one task attempt may ask for.
    pub max_requests_per_task: u32,
    /// Model requests the whole run may ask for, summed over tasks.
    pub max_requests_total: u32,
    /// Tool calls the whole run may make, summed over tasks.
    pub max_tool_calls_total: u32,
    /// Wall seconds one task attempt may ask for.
    pub max_wall_seconds_per_task: u32,
    /// Wall seconds the whole run may ask for, summed over tasks.
    pub max_run_seconds: u32,
    /// Acceptance criteria one task may list.
    pub max_acceptance: usize,
    /// Title length, in characters.
    pub max_title_chars: usize,
    /// Brief length, in characters.
    pub max_brief_chars: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_tasks: 8,
            max_plans: 3,
            max_requests_per_task: 24,
            max_requests_total: 96,
            max_tool_calls_total: 320,
            max_wall_seconds_per_task: 900,
            max_run_seconds: 3_600,
            max_acceptance: 8,
            max_title_chars: 120,
            max_brief_chars: 4_000,
        }
    }
}

impl Limits {
    /// The limits appended to the orchestrator prompt, one per line.
    ///
    /// Rendered from the value rather than written into the prompt's prose: the prose
    /// is `include_str!`d and shared by every run, so a number in it would either be
    /// wrong for a custom `Limits` or become a second source of truth.
    pub fn describe(&self) -> String {
        [
            format!("- at most {} task(s) in one plan", self.max_tasks),
            format!("- at most {} plan(s) per run", self.max_plans),
            format!(
                "- at most {} model request(s) per task, {} for the run",
                self.max_requests_per_task, self.max_requests_total
            ),
            format!(
                "- at most {} tool call(s) for the run",
                self.max_tool_calls_total
            ),
            format!(
                "- at most {}s per task, {}s for the run",
                self.max_wall_seconds_per_task, self.max_run_seconds
            ),
        ]
        .join("\n")
    }
}