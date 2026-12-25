//! Background delegation: admission, the start gate, the worker thread and the
//! outcome adapter.
//!
//! A background job is prepared and reserved on the parent turn, held behind a start
//! gate until the parent's tool result is persisted, and then run on a bounded worker
//! thread with its own database connection, its own history, a fail-closed approver
//! and a per-job cancellation token. Nothing here runs a tool call from `tools`:
//! that crate only owns the job registry.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

use chat_protocol::{ChatObserver, SessionOptions};
use store::{Session, Store};
use tools::{AgentOutcome, AgentOutcomeKind};

use crate::CancelToken;
use crate::subagent::{
    PreparedDelegation, SubagentReport, SubagentRequest, prepare_delegation_from_store,
    run_prepared,
};

/// The receipt the parent model sees, plus the gate that releases the worker after
/// that receipt is stored.
pub(crate) struct BackgroundLaunch {
    pub(crate) receipt: String,
    pub(crate) gate: BackgroundGate,
}

/// Holds a reserved job's worker until the parent result write commits.
///
/// `release` delivers the receipt-persisted signal and detaches the worker. Dropping
/// an unreleased gate sends the abort signal, joins the (still blocked) worker and
/// releases the registry reservation, so a failed result write leaves no live slot
/// and no provider request behind.
pub(crate) struct BackgroundGate {
    tx: Option<Sender<bool>>,
    handle: Option<JoinHandle<()>>,
    owner: String,
    job_id: String,
    committed: bool,
}

impl BackgroundGate {
    /// Releases the worker after the parent tool result is durable.
    pub(crate) fn release(mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(true);
        }
        self.committed = true;
        // Dropping the join handle detaches the running worker; the registry tracks
        // its progress and terminal outcome.
        self.handle.take();
    }
}

impl Drop for BackgroundGate {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(false);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        tools::release_agent_reservation(&self.owner, &self.job_id);
    }
}

/// Validates a background delegation request, reserves a slot, starts its gated
/// worker and returns the receipt.
///
/// `background_allowed` is the same gate used to advertise the `background` parameter
/// in this turn's schema, so a crafted argument in an unattended or otherwise
/// unsupported turn is rejected even if the provider sends it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn launch(
    parent_options: &SessionOptions,
    parent: &Session,
    parent_api_key: &str,
    store: &Store,
    parent_tools: &[String],
    request: &SubagentRequest,
    background_allowed: bool,
    require_findings: bool,
) -> Result<BackgroundLaunch, String> {
    if require_findings {
        return Err(
            "subagent: this flow requires a completed report inline; `background: true` is not \
             accepted here. Run the delegation in the foreground without `background`."
                .to_string(),
        );
    }
    if !background_allowed {
        return Err(
            "subagent: `background: true` is not available in this turn (it needs an interactive \
             root session with background sub-agent delegation enabled). Run the delegation in \
             the foreground without `background`."
                .to_string(),
        );
    }
    // Defense in depth: the same conditions as the advertised schema gate.
    let mode = crate::turn_mode();
    if !mode.interactive
        || !mode.background_subagents
        || !parent.parent_id.is_empty()
        || crate::subagent::current_depth() != 0
    {
        return Err(
            "subagent: `background: true` is not available in this turn (it needs an interactive \
             root session with background sub-agent delegation enabled). Run the delegation in \
             the foreground without `background`."
                .to_string(),
        );
    }
    if request.scope != tools::SubagentScope::Repo {
        return Err(
            "subagent: `background: true` requires the explicit read-only lane `scope: \"repo\"` \
             in this version. Pass `scope: \"repo\"`, or run the delegation in the foreground \
             without `background`."
                .to_string(),
        );
    }
    if !parent_tools.iter().any(|name| name == "background_poll")
        || !parent_tools.iter().any(|name| name == "background_kill")
    {
        return Err(
            "subagent: background jobs need `background_poll` and `background_kill` controls, and \
             this turn does not offer both. Run the delegation in the foreground without \
             `background`."
                .to_string(),
        );
    }
    let store_path = store.path().to_path_buf();
    if store_path == std::path::Path::new(":memory:") || store_path.as_os_str().is_empty() {
        return Err(
            "subagent: background sub-agents need a file-backed session database because the \
             worker opens its own connection. Use a file database, or run the delegation in the \
             foreground without `background`."
                .to_string(),
        );
    }

    // Resolve the target, read-only tool allowlist, options and prompt before any
    // reservation or worker exists, so an invalid agent/provider/effort/scope fails
    // without a stranded slot or a provider request.
    let prepared = prepare_delegation_from_store(
        parent_options,
        store,
        parent,
        parent_api_key,
        parent_tools,
        request,
        true,
    )
    .map_err(|error| format!("{:#}", error))?;
    if !prepared.tool_names.contains(&"background_poll")
        || !prepared.tool_names.contains(&"background_kill")
    {
        return Err(
            "subagent: background jobs need usable `background_poll` and `background_kill` \
             controls in the child's read-only tool list. Run the delegation in the foreground \
             without `background`."
                .to_string(),
        );
    }

    // Each job gets its own cancellation token, not the parent turn's token: Esc in
    // the parent turn must not cancel a background job, and killing one job must not
    // touch its siblings or the parent turn.
    let job_cancel = CancelToken::default();
    let cancel_callback: tools::AgentCancel = {
        let token = job_cancel.clone();
        std::sync::Arc::new(move || token.cancel())
    };
    // Reserve before launching the worker thread: reservations count against both
    // caps, and a failed start below releases this slot.
    let owner = parent.id.clone();
    let label = prepared.target.agent.clone();
    let job_id = tools::reserve_agent_job(&owner, &label, cancel_callback)?;

    let (tx, rx) = channel::<bool>();
    let worker_owner = owner.clone();
    let worker_id = job_id.clone();
    let worker_cancel = job_cancel;
    let worker_path = store_path;
    let spawn = std::thread::Builder::new()
        .name(format!("agent-{job_id}"))
        .spawn(move || {
            worker_main(
                prepared,
                worker_path,
                worker_owner,
                worker_id,
                worker_cancel,
                rx,
            )
        });
    let handle = match spawn {
        Ok(handle) => handle,
        Err(error) => {
            tools::release_agent_reservation(&owner, &job_id);
            return Err(format!(
                "subagent: could not start the background worker: {error}"
            ));
        }
    };

    let receipt = format!(
        "background job {job_id} accepted: agent '{label}' is starting in the read-only 'repo' lane.\n\
         - This is a receipt, not findings: the sub-agent has not produced a report yet.\n\
         - Poll with background_poll {{\"id\":\"{job_id}\"}} for state, progress and the final report.\n\
         - Stop it with background_kill {{\"id\":\"{job_id}\"}}.\n\
         - Its final report stays readable in this session while retained; poll by id."
    );
    Ok(BackgroundLaunch {
        receipt,
        gate: BackgroundGate {
            tx: Some(tx),
            handle: Some(handle),
            owner,
            job_id,
            committed: false,
        },
    })
}

fn worker_main(
    prepared: PreparedDelegation,
    store_path: PathBuf,
    owner: String,
    job_id: String,
    cancel: CancelToken,
    gate: Receiver<bool>,
) {
    match gate.recv() {
        Ok(true) => {}
        // The parent aborted before persisting the receipt: no work, no terminal
        // update; the parent releases the reservation.
        _ => return,
    }
    let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        worker_run(prepared, store_path, &owner, &job_id, &cancel)
    })) {
        Ok(outcome) => outcome,
        Err(_) => AgentOutcome {
            kind: AgentOutcomeKind::Failed,
            child_session_id: String::new(),
            report: "background sub-agent worker panicked before producing a report".to_string(),
            stopped: Some("worker panicked".to_string()),
        },
    };
    tools::complete_agent_job(&owner, &job_id, outcome);
}

fn failed_outcome(report: String) -> AgentOutcome {
    AgentOutcome {
        kind: AgentOutcomeKind::Failed,
        child_session_id: String::new(),
        report: report.clone(),
        stopped: Some(report),
    }
}

fn cancelled_before_start(reason: &str) -> AgentOutcome {
    AgentOutcome {
        kind: AgentOutcomeKind::Cancelled,
        child_session_id: String::new(),
        report: format!(
            "[stopped: cancelled before the worker started ({reason}); no provider request was made]"
        ),
        stopped: Some(reason.to_string()),
    }
}

fn worker_run(
    prepared: PreparedDelegation,
    store_path: PathBuf,
    owner: &str,
    job_id: &str,
    cancel: &CancelToken,
) -> AgentOutcome {
    if cancel.is_cancelled() {
        return cancelled_before_start("cancellation requested");
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            return failed_outcome(format!(
                "background sub-agent could not start its runtime: {error}"
            ));
        }
    };
    runtime.block_on(async move {
        // A worker opens its own connection to the selected database. An open or
        // lock failure ends this job; it never falls back to the default database.
        let mut store = match Store::open(&store_path) {
            Ok(store) => store,
            Err(error) => {
                return failed_outcome(format!(
                    "background sub-agent could not open the session database at {}: {error:#}; \
                     no provider request was made",
                    store_path.display()
                ));
            }
        };
        if cancel.is_cancelled() {
            return cancelled_before_start("cancellation requested");
        }
        let client = match reqwest::Client::builder().build() {
            Ok(client) => client,
            Err(error) => {
                return failed_outcome(format!(
                    "background sub-agent could not create its HTTP client: {error}"
                ));
            }
        };
        let mut observer = WorkerObserver {
            owner: owner.to_string(),
            job_id: job_id.to_string(),
            steps: 0,
        };
        // Fail closed: a background worker has no human to ask, so any permission rule
        // that would need approval is denied.
        let mut deny = permissions::DenyApprover;
        let mut on_session = |session_id: &str| tools::mark_agent_started(owner, job_id, session_id);
        let result = run_prepared(
            &client,
            prepared,
            &mut store,
            &mut observer,
            &mut deny,
            cancel,
            &mut on_session,
        )
        .await;
        classify_outcome(result, owner, job_id, cancel)
    })
}

/// Translates the shared report and error shapes into one terminal registry outcome.
fn classify_outcome(
    result: anyhow::Result<SubagentReport>,
    owner: &str,
    job_id: &str,
    cancel: &CancelToken,
) -> AgentOutcome {
    match result {
        Ok(report) => {
            let cancelled = report.cancelled || cancel.is_cancelled();
            let kind = if cancelled {
                AgentOutcomeKind::Cancelled
            } else if report.stopped.is_some() {
                AgentOutcomeKind::Failed
            } else {
                AgentOutcomeKind::Completed
            };
            let stopped = report
                .stopped
                .clone()
                .or_else(|| cancelled.then(|| "cancelled".to_string()));
            AgentOutcome {
                kind,
                child_session_id: report.session_id.clone(),
                report: report.to_tool_text(),
                stopped,
            }
        }
        Err(error) => {
            let cancelled = cancel.is_cancelled() || tools::agent_cancel_requested(owner, job_id);
            let text = format!("background sub-agent worker failed: {error:#}");
            if cancelled {
                AgentOutcome {
                    kind: AgentOutcomeKind::Cancelled,
                    child_session_id: String::new(),
                    report: format!("[stopped: cancelled]\n{text}"),
                    stopped: Some("cancelled".to_string()),
                }
            } else {
                failed_outcome(text)
            }
        }
    }
}

/// Counts completed tool calls for the bounded active-job progress snapshot without
/// touching the parent turn's observer or UI.
struct WorkerObserver {
    owner: String,
    job_id: String,
    steps: usize,
}

impl ChatObserver for WorkerObserver {
    fn tool_result(&mut self, _name: &str, _text: &str, _is_error: bool) {
        self.steps = self.steps.saturating_add(1);
        tools::update_agent_progress(&self.owner, &self.job_id, self.steps);
    }
}
