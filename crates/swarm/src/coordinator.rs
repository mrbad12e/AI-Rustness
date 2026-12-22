//! Slice B's runtime half: create a run, ask the orchestrator for one plan, judge it by
//! code, and record the outcome in the ledger. **No worker starts and no command runs.**
//!
//! The shape is one bounded loop rather than an open-ended agent turn:
//!
//! 1. create the run row (`created`), append `run_created`, move to `planning`;
//! 2. ask the orchestrator for a plan — one tool-less request whose reply is held to a
//!    response schema, so the run cannot do anything else with the model;
//! 3. judge the reply with [`crate::validate`], which is where every rule lives;
//! 4. on refusal, tell the model **every** fault and try again, up to
//!    [`crate::Limits::max_plans`] rounds; on acceptance, record the plan and move to
//!    `active`.
//!
//! Bounded matters more than clever here. The measured failure mode (a worker looping
//! for 32,000 tokens) is what an unbounded coordinator turn would look like with a
//! bigger blast radius, so the round count is a `Limits` value and the request is
//! tool-less by construction: `chat::complete` offers no tools at all.
//!
//! Why a schema and not a `swarm_propose_plan` tool, which §3 proposes: a tool would
//! have to be executed by the harness's tool loop, and that loop has no seam for a
//! coordinator-owned tool — `execute_tool` is the only executor, and it is synchronous.
//! The tool form becomes worthwhile when the orchestrator has a *multi-action* loop
//! (assign, inspect, finish) in Slice C; a single bounded proposal does not need it, and
//! inventing an interception point now would put coordinator state into `chat`.

use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow, ensure};
use chat_protocol::{ChatMessage, Role};
use reqwest::Client;
use store::{RequestKind, Session, Store, SwarmStatus};

use crate::candidates::Candidates;
use crate::format::{extract_json, plan_format};
use crate::limits::Limits;
use crate::validate::{AcceptedPlan, Context as PlanContext, Refused, parse_plan, validate_plan};

/// The orchestrator procedure, versioned with this crate.
///
/// `include_str!` rather than a file read: the prompt names the fields the validator
/// accepts, so the two must ship in one diff, and a run must not be able to lose its
/// instructions because a path moved. The user-installed `swarm-god` agent is the
/// *interactive* persona and is deliberately a separate copy — see `docs/swarm.md`.
pub const PROMPT: &str = include_str!("coordinator.md");

/// The ledger's protocol version for runs this build creates.
const PROTOCOL_VERSION: i64 = 1;

/// How much of a refused reply is echoed back for correction.
///
/// The reply is model output and may be enormous (a looping worker produced 16,000
/// characters); echoing all of it into the next request would spend the run's context
/// repeating a plan that was already refused. The audit line is what the model needs.
const ECHO_CHARS: usize = 2_000;

/// What every entry point must supply.
///
/// One struct, constructed by the `@swarm-god` mention and — later — by any other surface, so an entry
/// point cannot carry its own execution or permission logic.
pub struct RunRequest {
    /// What the human asked for, verbatim.
    pub goal: String,
    /// The session that owns the run, for the ledger's `owner_session_id`.
    pub owner_session_id: String,
    /// The project the run works on: workspace paths resolve against it.
    pub project_root: PathBuf,
    /// Hard ceilings. Not advisory: a plan over them is refused.
    pub limits: Limits,
    /// What this machine can run, so a plan naming anything else is refused rather
    /// than failing later at the worker.
    pub candidates: Candidates,
    /// The orchestrator's provider/model/dialect, resolved by the caller from its own
    /// provider configuration. Its session id is where the run's model cost is
    /// attributed, so the caller — not this module — decides who the orchestrator is.
    pub orchestrator: Session,
    /// The orchestrator's API key, read by the caller for the orchestrator's provider.
    pub api_key: String,
}

/// A run that planned successfully.
#[derive(Debug, Clone)]
pub struct StartedRun {
    pub id: String,
    /// The accepted plan, in execution order.
    pub plan: AcceptedPlan,
    /// Which proposal round produced it (1 for a first-try plan).
    pub rounds: u32,
}

/// Create a run and drive it as far as an accepted plan.
///
/// Returns only when the run holds an accepted plan; every other outcome is an `Err`
/// with the run already moved to `failed` (or `cancelled`) and the reason in the
/// ledger, so a caller that reports the error leaves a diagnosable trail behind it.
pub async fn start(
    client: &Client,
    store: &mut Store,
    request: RunRequest,
    cancel: &chat::CancelToken,
) -> Result<StartedRun> {
    start_with_policy(client, store, request, cancel, true).await
}

pub(crate) async fn start_with_policy(
    client: &Client,
    store: &mut Store,
    request: RunRequest,
    cancel: &chat::CancelToken,
    allow_writes: bool,
) -> Result<StartedRun> {
    ensure!(
        request.limits.max_plans > 0,
        "a run with max_plans = 0 could never propose a plan"
    );
    ensure!(
        !request.goal.trim().is_empty(),
        "a run needs a goal: `@swarm-god <goal>` describes what to accomplish"
    );

    let run_id = uuid::Uuid::now_v7().to_string();
    let root = request.project_root.to_string_lossy().to_string();
    store
        .create_run(
            &run_id,
            &request.owner_session_id,
            &request.orchestrator.id,
            &root,
            SwarmStatus::Created,
            PROTOCOL_VERSION,
        )
        .with_context(|| format!("creating swarm run {run_id}"))?;
    event(
        store,
        &run_id,
        "coordinator",
        &request.owner_session_id,
        "run_created",
        serde_json::json!({
            "goal": request.goal,
            "project_root": root,
            "orchestrator": {
                "session_id": request.orchestrator.id,
                "provider": request.orchestrator.provider,
                "model": request.orchestrator.model,
            },
            "limits": limits_payload(&request.limits),
        }),
    )?;
    transition(
        store,
        &run_id,
        SwarmStatus::Planning,
        &request.owner_session_id,
    )?;

    // Review requests disable writes before validation; general runs can
    // accept scoped writes. Worktrees are refused independently.
    let context = PlanContext {
        limits: request.limits,
        candidates: request.candidates.clone(),
        root: request.project_root.clone(),
        allow_writes,
    };

    let mut prompt = system_prompt(&request);
    if !allow_writes {
        prompt
            .push_str("\nThis review is read-only. Do not propose writable tasks or write scopes.");
    }
    let mut messages = vec![
        ChatMessage::new(Role::SYSTEM, prompt),
        ChatMessage::new(Role::USER, "Propose the plan now."),
    ];
    let mut last_refusal = String::new();

    for round in 1..=request.limits.max_plans {
        if cancel.is_cancelled() {
            transition(
                store,
                &run_id,
                SwarmStatus::Cancelling,
                &request.owner_session_id,
            )?;
            transition(
                store,
                &run_id,
                SwarmStatus::Cancelled,
                &request.owner_session_id,
            )?;
            return Err(anyhow!("run {run_id} was cancelled while planning"));
        }

        let mut usage = None;
        let reply = match chat::complete(
            client,
            &request.orchestrator,
            &request.api_key,
            &messages,
            Some(&plan_format()),
            cancel,
            &mut usage,
        )
        .await
        {
            Ok(reply) => reply,
            Err(error) => {
                let reason = format!("{error:#}");
                let _ = fail(store, &run_id, &reason, &request.owner_session_id);
                return Err(
                    error.context(format!("run {run_id}: orchestrator request {round} failed"))
                );
            }
        };
        record_usage(store, &request, usage)?;

        match judge(&reply, &context) {
            Ok(plan) => {
                event(
                    store,
                    &run_id,
                    "orchestrator",
                    &request.orchestrator.model,
                    "plan_accepted",
                    serde_json::json!({
                        "round": round,
                        "tasks": tasks_payload(&plan),
                    }),
                )?;
                // Tasks become rows before the run goes active, so a scheduler pass
                // never sees an active run with no work in its ledger, and a restart
                // recovers the plan from the database rather than from an event blob.
                store_plan(store, &run_id, &plan)?;
                transition(
                    store,
                    &run_id,
                    SwarmStatus::Active,
                    &request.owner_session_id,
                )?;
                return Ok(StartedRun {
                    id: run_id,
                    plan,
                    rounds: round,
                });
            }
            Err(refusal) => {
                last_refusal = refusal.audit();
                event(
                    store,
                    &run_id,
                    "coordinator",
                    &request.owner_session_id,
                    "plan_refused",
                    serde_json::json!({
                        "round": round,
                        "codes": refusal.codes(),
                        "audit": last_refusal,
                    }),
                )?;
                // The model's own reply is echoed back so the correction has a subject;
                // clipped, because a looping reply must not become the next request.
                messages.push(ChatMessage::new(Role::ASSISTANT, clip(&reply, ECHO_CHARS)));
                messages.push(ChatMessage::new(
                    Role::USER,
                    format!(
                        "That plan was refused. {last_refusal}\n\n\
                         Every reason is listed above. Reply again with one corrected JSON \
                         object and nothing else."
                    ),
                ));
            }
        }
    }

    let reason = format!(
        "no acceptable plan after {} attempt(s): {last_refusal}",
        request.limits.max_plans
    );
    fail(store, &run_id, &reason, &request.owner_session_id)?;
    Err(anyhow!("run {run_id}: {reason}"))
}

/// The orchestrator's system prompt: the code-owned procedure plus this run's facts.
///
/// The facts are appended rather than written into the prose because the prose is
/// shared by every run: a number in it would be wrong for a custom [`Limits`], and a
/// candidate list in it would be wrong on another machine.
pub fn system_prompt(request: &RunRequest) -> String {
    let candidates = if request.candidates.providers.is_empty() {
        "- providers: none configured".to_string()
    } else {
        format!("- providers: {}", request.candidates.providers.join(", "))
    };
    // Models are listed per provider, because a model id names a model *on* an
    // endpoint: the plan names both together (`model-without-provider` is already a
    // refusal), so the planner has to see which list each model belongs to. A
    // provider with no recorded list says so rather than listing nothing, which
    // would read as "it serves no model".
    let mut models = String::new();
    for provider in &request.candidates.providers {
        let known = request.candidates.models_for(provider);
        if known.is_empty() {
            models.push_str(&format!(
                "\n  - {provider}: any model (no roster entry for it)"
            ));
        } else {
            models.push_str(&format!("\n  - {provider}: {}", known.join(", ")));
        }
    }
    let models = if models.is_empty() {
        "- models: none recorded".to_string()
    } else {
        format!("- models:{models}")
    };
    let agents = if request.candidates.agents.is_empty() {
        "- agents: none installed".to_string()
    } else {
        format!("- agents: {}", request.candidates.agents.join(", "))
    };
    format!(
        "{PROMPT}\n\n\
         # This run\n\n\
         Goal: {goal}\n\
         Project root: {root}\n\n\
         ## Hard limits\n\n\
         {limits}\n\n\
         ## What is installed\n\n\
         {candidates}\n\
         {models}\n\
         {agents}\n",
        goal = request.goal.trim(),
        root = request.project_root.display(),
        limits = request.limits.describe(),
    )
}

/// Judge one reply: find its JSON, parse it as a plan, then apply the rules.
///
/// The three failures stay distinguishable in the ledger — no JSON at all, JSON that is
/// not a plan, and a plan that breaks a rule — because they need different corrections.
pub(crate) fn judge(reply: &str, context: &PlanContext) -> Result<AcceptedPlan, Refused> {
    let object = extract_json(reply).ok_or_else(|| {
        Refused::one(
            "unreadable-reply",
            format!(
                "the reply held no JSON object ({} bytes): {}",
                reply.len(),
                clip(reply.trim(), 200)
            ),
        )
    })?;
    let plan = parse_plan(object)?;
    validate_plan(&plan, context)
}

fn limits_payload(limits: &Limits) -> serde_json::Value {
    serde_json::json!({
        "max_tasks": limits.max_tasks,
        "max_plans": limits.max_plans,
        "max_requests_per_task": limits.max_requests_per_task,
        "max_requests_total": limits.max_requests_total,
        "max_tool_calls_total": limits.max_tool_calls_total,
        "max_wall_seconds_per_task": limits.max_wall_seconds_per_task,
        "max_run_seconds": limits.max_run_seconds,
    })
}

/// The accepted plan as the ledger stores it.
///
/// Written field by field rather than by deriving `Serialize` on the accepted types:
/// the event payload is the run's auditable record, so the shape is deliberately
/// explicit here, where a change to it is visible in the diff.
fn tasks_payload(plan: &AcceptedPlan) -> serde_json::Value {
    let tasks: Vec<serde_json::Value> = plan
        .tasks
        .iter()
        .map(|task| {
            serde_json::json!({
                "id": task.id,
                "index": task.index,
                "title": task.title,
                "brief": task.brief,
                "role": task.role,
                "agent": task.agent,
                "provider": task.provider,
                "model": task.model,
                "depends_on": task.depends_on,
                "workspace_mode": task.workspace_mode.to_string(),
                "capability": task.capability.to_string(),
                "workspace": task.workspace.as_ref().map(|path| path.display().to_string()),
                "acceptance": task.acceptance,
                "budget": {
                    "requests": task.budget.requests,
                    "tool_calls": task.budget.tool_calls,
                    "wall_seconds": task.budget.wall_seconds,
                },
            })
        })
        .collect();
    serde_json::json!({ "tasks": tasks })
}

/// Stores every accepted task as a row, in execution order.
///
/// The ids and the order are the accepted plan's, not the proposal's: a scheduler that
/// re-derived either would be the second writer this slice forbids.
pub(crate) fn store_plan(store: &mut Store, run_id: &str, plan: &AcceptedPlan) -> Result<()> {
    for (position, task) in plan.tasks.iter().enumerate() {
        store
            .create_task(store::NewSwarmTask {
                run_id,
                id: &task.id,
                plan_index: position,
                title: &task.title,
                brief: &task.brief,
                acceptance: &task.acceptance,
                role: &task.role,
                agent: task.agent.as_deref().unwrap_or(""),
                provider: task.provider.as_deref().unwrap_or(""),
                model: task.model.as_deref().unwrap_or(""),
                capability: &task.capability.to_string(),
                write_scopes: &task.write_scopes,
                depends_on: &task.depends_on,
                exclusive: task.exclusive,
            })
            .with_context(|| format!("storing task {} of run {run_id}", task.id))?;
    }
    event(
        store,
        run_id,
        "coordinator",
        "",
        "plan_stored",
        serde_json::json!({ "tasks": plan.tasks.iter().map(|task| task.id.clone()).collect::<Vec<_>>() }),
    )
}

/// Move the run and record the move.
///
/// A status change with no event would leave a reader unable to tell a run that was
/// cancelled from one that crashed, so the pair travels together at every call site
/// here. `set_run_status` itself refuses an edge §4 does not draw.
fn transition(store: &mut Store, run_id: &str, next: SwarmStatus, actor_id: &str) -> Result<()> {
    let run = store
        .set_run_status(run_id, next)
        .with_context(|| format!("moving run {run_id} to {next}"))?;
    event(
        store,
        run_id,
        "coordinator",
        actor_id,
        "run_status",
        serde_json::json!({ "to": run.status.as_str() }),
    )
}

/// Record why a run ended, then move it to `failed`.
fn fail(store: &mut Store, run_id: &str, reason: &str, actor_id: &str) -> Result<()> {
    event(
        store,
        run_id,
        "coordinator",
        actor_id,
        "run_failed",
        serde_json::json!({ "reason": clip(reason, ECHO_CHARS) }),
    )?;
    store
        .set_run_status(run_id, SwarmStatus::Failed)
        .with_context(|| format!("failing run {run_id}"))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn event(
    store: &mut Store,
    run_id: &str,
    actor_kind: &str,
    actor_id: &str,
    event_type: &str,
    payload: serde_json::Value,
) -> Result<()> {
    store
        .append_event(
            run_id, "", "", "", actor_kind, actor_id, event_type, &payload,
        )
        .with_context(|| format!("recording {event_type} for run {run_id}"))?;
    Ok(())
}

/// Attribute the orchestrator request's tokens to the orchestrator session.
///
/// A provider that omits `usage` (or reports zeroes) gets no row: an absent count is
/// not a free request, and a zero row would count the request while adding nothing.
/// The kind is [`RequestKind::Swarm`], which is what keeps `/cost` from merging the
/// orchestrator into "other" (review question 10).
fn record_usage(
    store: &Store,
    request: &RunRequest,
    usage: Option<chat_protocol::TokenUsage>,
) -> Result<()> {
    let Some(usage) = usage else { return Ok(()) };
    if usage.input == 0 && usage.output == 0 {
        return Ok(());
    }
    store
        .record_usage(
            &request.orchestrator.id,
            RequestKind::Swarm,
            &request.orchestrator.model,
            usage.input,
            usage.output,
        )
        .context("recording orchestrator usage")
}

/// `text` cut to `max` characters, marked when it was.
pub(crate) fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max).collect();
    clipped.push('…');
    clipped
}
