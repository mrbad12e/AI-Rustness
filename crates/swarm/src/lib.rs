//! The coordinator's plan contract: what an orchestrator may propose, and what the
//! code accepts.
//!
//! This crate is the *validation* half of `coordinator::start`
//! (`docs/swarm-architecture.md` §14, Slice B). It deliberately depends on nothing
//! that can reach the network, a database or a terminal: a plan is judged here, so
//! every rejection is a test that needs no API key and no server. The runtime half —
//! the orchestrator turn, worker attempts, the mailbox — lives above it.
//!
//! The three moving parts:
//!
//! - [`plan`]: the JSON shape an orchestrator proposes (§4's schema), parsed with
//!   `deny_unknown_fields`, because a control message whose field this build does not
//!   understand must be refused rather than half-applied.
//! - [`limits`]: the run-level ceilings a proposal is measured against.
//! - [`validate`]: the rules, each with a stable code and an audit sentence, so a
//!   refused plan can be answered in one turn with the whole list of faults.
//!
//! What this crate does **not** decide: permission rules (an accepted plan grants
//! nothing — the worker's policy is derived separately), workspace creation, and
//! whether a run may start at all (that is `RunRequest` and the human's consent).

pub mod budget;
pub mod candidates;
pub mod coordinator;
pub mod decision;
pub mod format;
pub mod limits;
pub mod plan;
pub mod recover;
pub mod review;
pub mod run;
pub mod scheduler;
pub mod scope;
pub mod validate;
pub mod worker;
mod worker_policy;

pub use budget::Budget;
pub use candidates::Candidates;
pub use coordinator::{RunRequest, StartedRun, start, system_prompt};
pub use decision::{DecisionAction, DecisionReply, DecisionSettings, DecisionWire};
pub use format::{extract_json, plan_format};
pub use limits::Limits;
pub use plan::{Capability, ProposedPlan, ProposedTask, WorkspaceMode};
pub use recover::{Recovery, recover};
pub use review::{ReviewResult, TaskReport, render, review, review_with_decision};
pub use run::{Finished, drive};
pub use scheduler::{Decision, RunOutcome, Start, Wake, decide};
pub use scope::{Compiled, Scope, ScopeError, compile as compile_scope};
pub use validate::{
    AcceptedPlan, AcceptedTask, Context, Refused, Rejection, parse_plan, validate_plan,
};
pub use worker::{
    AttemptOutcome, NoWorkerHost, WorkerHost, WorkerSpec, WorkerTarget, run_attempt,
    set_worker_host, worker_host,
};

#[cfg(test)]
#[path = "../test/plan.rs"]
mod plan_tests;

#[cfg(test)]
#[path = "../test/coordinator.rs"]
mod coordinator_tests;

#[cfg(test)]
#[path = "../test/live.rs"]
mod live_tests;

#[cfg(test)]
#[path = "../test/scope.rs"]
mod scope_tests;

#[cfg(test)]
#[path = "../test/worker_rules.rs"]
mod worker_rules_tests;

#[cfg(test)]
#[path = "../test/scheduler.rs"]
mod scheduler_tests;

#[cfg(test)]
#[path = "../test/hermetic.rs"]
mod hermetic_tests;
