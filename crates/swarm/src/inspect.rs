//! Read-only run inspection by run id.
//!
//! The query reads only committed ledger rows and never calls a provider, moves a
//! mailbox cursor, applies a decision or appends a transcript row. Every string and
//! list is bounded so a large run cannot produce an unbounded report.

use anyhow::{Result, anyhow};
use serde_json::Value;
use store::{Store, SwarmStatus};

/// Maximum rows returned per collection by an inspection.
pub const MAX_INSPECTION_ROWS: usize = 500;
/// Maximum characters kept from one unbounded string field.
pub const MAX_INSPECTION_TEXT: usize = 2_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunInspection {
    pub run_id: String,
    pub owner_session_id: String,
    pub orchestrator_session_id: String,
    pub project_root: String,
    pub status: SwarmStatus,
    pub revision: i64,
    pub goal: String,
    pub final_answer: String,
    pub outcome: String,
    pub created_at: String,
    pub updated_at: String,
    pub limits: Option<Value>,
    pub tasks: Vec<TaskInspection>,
    pub attempts: Vec<AttemptInspection>,
    pub evidence: Vec<EvidenceInspection>,
    pub decisions: Vec<DecisionInspection>,
    pub reservations: Vec<ReservationInspection>,
    pub events: Vec<EventInspection>,
    pub usage: Vec<UsageInspection>,
    pub charged_requests: i64,
    pub pending_requests: i64,
    pub unknown_requests: i64,
    /// Configured request ceiling minus charged reservations, when the run
    /// recorded a numeric `max_requests_total`.
    pub remaining_requests: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageInspection {
    pub session_id: String,
    pub kind: String,
    pub model: String,
    pub input: i64,
    pub output: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskInspection {
    pub id: String,
    pub plan_index: usize,
    pub title: String,
    pub role: String,
    pub agent: String,
    pub capability: String,
    pub provider: String,
    pub model: String,
    pub depends_on: Vec<String>,
    pub status: String,
    pub worker_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptInspection {
    pub id: String,
    pub task_id: String,
    pub worker_id: String,
    pub session_id: String,
    pub status: String,
    pub reason: String,
    pub output_chars: i64,
    pub started_at: String,
    pub ended_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceInspection {
    pub id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub status: String,
    pub accepted: bool,
    pub superseded: bool,
    pub clipped: bool,
    pub output_chars: i64,
    pub excerpt: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionInspection {
    pub round: i64,
    pub trigger: String,
    pub snapshot_id: String,
    pub provider: String,
    pub model: String,
    pub status: String,
    pub verdict: String,
    pub reason: String,
    pub applied_event: String,
    pub parse_error: String,
    pub proposal_excerpt: String,
    pub usage_input: i64,
    pub usage_output: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservationInspection {
    pub kind: String,
    pub reference: String,
    pub requests: i64,
    pub status: String,
    pub created_at: String,
    pub settled_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventInspection {
    pub seq: i64,
    pub event_type: String,
    pub task_id: String,
    pub worker_id: String,
    pub attempt_id: String,
    pub payload_excerpt: String,
    pub created_at: String,
}

/// Clip one string to [`MAX_INSPECTION_TEXT`], announcing truncation.
pub fn clip_text(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max).collect();
    clipped.push_str(" [truncated]");
    clipped
}

/// Inspect one run by id without any side effect.
pub fn inspect(store: &Store, run_id: &str) -> Result<RunInspection> {
    let run = store
        .get_run(run_id)?
        .ok_or_else(|| anyhow!("run {run_id} does not exist"))?;
    let events = store.list_events(run_id, 0, MAX_INSPECTION_ROWS)?;
    let goal = events
        .iter()
        .find(|event| event.event_type == "run_created")
        .and_then(|event| event.payload_json.get("goal"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let limits = events
        .iter()
        .find(|event| event.event_type == "run_created")
        .and_then(|event| event.payload_json.get("limits"))
        .cloned();
    let finish = events
        .iter()
        .rev()
        .find(|event| event.event_type == "run_finished");
    let final_answer = finish
        .and_then(|event| event.payload_json.get("answer"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let outcome = finish
        .and_then(|event| event.payload_json.get("outcome"))
        .and_then(Value::as_str)
        .unwrap_or(run.status.as_str())
        .to_string();

    let tasks = store
        .list_tasks(run_id)?
        .into_iter()
        .take(MAX_INSPECTION_ROWS)
        .map(|task| TaskInspection {
            id: task.id,
            plan_index: task.plan_index,
            title: clip_text(&task.title, MAX_INSPECTION_TEXT),
            role: task.role,
            agent: task.agent,
            capability: task.capability,
            provider: task.provider,
            model: task.model,
            depends_on: task.depends_on,
            status: task.status.as_str().to_string(),
            worker_id: task.worker_id,
        })
        .collect();

    let attempts: Vec<AttemptInspection> = store
        .list_attempts(run_id)?
        .into_iter()
        .take(MAX_INSPECTION_ROWS)
        .map(|attempt| AttemptInspection {
            id: attempt.id,
            task_id: attempt.task_id,
            worker_id: attempt.worker_id,
            session_id: attempt.session_id,
            status: attempt.status.as_str().to_string(),
            reason: clip_text(&attempt.reason, MAX_INSPECTION_TEXT),
            output_chars: attempt.output_chars,
            started_at: attempt.started_at,
            ended_at: attempt.ended_at,
        })
        .collect();

    let evidence = store
        .list_evidence(run_id)?
        .into_iter()
        .take(MAX_INSPECTION_ROWS)
        .map(|entry| EvidenceInspection {
            id: entry.id,
            task_id: entry.task_id,
            attempt_id: entry.attempt_id,
            status: entry.status,
            accepted: entry.accepted,
            superseded: entry.superseded,
            clipped: entry.clipped,
            output_chars: entry.output_chars,
            excerpt: clip_text(&entry.content, MAX_INSPECTION_TEXT),
        })
        .collect();

    let decisions = store
        .list_decisions(run_id)?
        .into_iter()
        .take(MAX_INSPECTION_ROWS)
        .map(|decision| DecisionInspection {
            round: decision.round,
            trigger: decision.trigger,
            snapshot_id: decision.snapshot_id,
            provider: decision.provider,
            model: decision.model,
            status: decision.status,
            verdict: decision.verdict,
            reason: clip_text(&decision.reason, MAX_INSPECTION_TEXT),
            applied_event: decision.applied_event,
            parse_error: clip_text(&decision.parse_error, MAX_INSPECTION_TEXT),
            proposal_excerpt: clip_text(&decision.proposal_json, MAX_INSPECTION_TEXT),
            usage_input: decision.usage_input,
            usage_output: decision.usage_output,
        })
        .collect();

    let reservations = store
        .list_reservations(run_id, MAX_INSPECTION_ROWS)?
        .into_iter()
        .map(|reservation| ReservationInspection {
            kind: reservation.kind,
            reference: reservation.reference,
            requests: reservation.requests,
            status: reservation.status,
            created_at: reservation.created_at,
            settled_at: reservation.settled_at,
        })
        .collect();

    let event_rows = events
        .into_iter()
        .map(|event| EventInspection {
            seq: event.seq,
            event_type: event.event_type,
            task_id: event.task_id,
            worker_id: event.worker_id,
            attempt_id: event.attempt_id,
            payload_excerpt: clip_text(&event.payload_json.to_string(), MAX_INSPECTION_TEXT),
            created_at: event.created_at,
        })
        .collect();
    let totals = store.reservation_totals(run_id)?;

    // Usage is collected from the orchestrator session and the distinct worker
    // sessions named by attempts. The owner chat session is excluded because it
    // may contain unrelated chat usage; no event is recorded here.
    let mut session_ids = vec![run.orchestrator_session_id.clone()];
    for attempt in &attempts {
        if !attempt.session_id.is_empty() && !session_ids.contains(&attempt.session_id) {
            session_ids.push(attempt.session_id.clone());
        }
    }
    let mut usage = Vec::new();
    'sessions: for session_id in &session_ids {
        for event in store.usage_events(session_id)? {
            if usage.len() >= MAX_INSPECTION_ROWS {
                break 'sessions;
            }
            usage.push(UsageInspection {
                session_id: session_id.clone(),
                kind: event.kind.as_str().to_string(),
                model: clip_text(&event.model, MAX_INSPECTION_TEXT),
                input: event.input as i64,
                output: event.output as i64,
                created_at: event.created_at,
            });
        }
    }
    let remaining_requests = limits
        .as_ref()
        .and_then(|limits| limits.get("max_requests_total"))
        .and_then(Value::as_u64)
        .map(|limit| limit.saturating_sub(totals.charged().max(0) as u64));

    Ok(RunInspection {
        run_id: run.id,
        owner_session_id: run.owner_session_id,
        orchestrator_session_id: run.orchestrator_session_id,
        project_root: run.project_root,
        status: run.status,
        revision: store.run_revision(run_id)?,
        goal: clip_text(&goal, MAX_INSPECTION_TEXT),
        final_answer: clip_text(&final_answer, MAX_INSPECTION_TEXT),
        outcome,
        created_at: run.created_at,
        updated_at: run.updated_at,
        limits,
        tasks,
        attempts,
        evidence,
        decisions,
        reservations,
        events: event_rows,
        usage,
        charged_requests: totals.charged(),
        pending_requests: totals.pending,
        unknown_requests: totals.unknown,
        remaining_requests,
    })
}

/// A bounded, deterministic text rendering shared by any inspection surface.
pub fn render(inspection: &RunInspection) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "swarm run {}: {} (outcome: {}, revision: {})\n",
        inspection.run_id,
        inspection.status.as_str(),
        inspection.outcome,
        inspection.revision
    ));
    if !inspection.goal.is_empty() {
        out.push_str(&format!("goal: {}\n", inspection.goal));
    }
    if let Some(limits) = &inspection.limits {
        out.push_str(&format!("limits: {limits}\n"));
    }
    out.push_str(&format!(
        "requests charged: {} (pending {}, unknown {})\n",
        inspection.charged_requests, inspection.pending_requests, inspection.unknown_requests
    ));
    if let Some(remaining) = inspection.remaining_requests {
        out.push_str(&format!("requests remaining: {remaining}\n"));
    }
    if !inspection.final_answer.is_empty() {
        out.push_str("\n## Final answer\n");
        out.push_str(&inspection.final_answer);
        if !inspection.final_answer.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("\n## Tasks\n");
    if inspection.tasks.is_empty() {
        out.push_str("(none)\n");
    }
    for task in &inspection.tasks {
        out.push_str(&format!(
            "- {} {} [{}] role={} capability={} depends_on={} status={} endpoint={}/{}\n",
            task.id,
            task.title,
            task.plan_index,
            task.role,
            task.capability,
            if task.depends_on.is_empty() {
                "-".to_string()
            } else {
                task.depends_on.join(",")
            },
            task.status,
            if task.provider.is_empty() {
                "-"
            } else {
                &task.provider
            },
            if task.model.is_empty() {
                "-"
            } else {
                &task.model
            }
        ));
    }
    if !inspection.evidence.is_empty() {
        out.push_str("\n## Evidence\n");
        for entry in &inspection.evidence {
            out.push_str(&format!(
                "- {} task={} attempt={} status={} accepted={} superseded={} chars={}{}\n",
                entry.id,
                entry.task_id,
                entry.attempt_id,
                entry.status,
                entry.accepted,
                entry.superseded,
                entry.output_chars,
                if entry.clipped { " clipped" } else { "" }
            ));
        }
    }
    if !inspection.decisions.is_empty() {
        out.push_str("\n## Decisions\n");
        for decision in &inspection.decisions {
            out.push_str(&format!(
                "- round {} {} -> {} status={} verdict={} applied={} usage={}/{} {}\n",
                decision.round,
                decision.trigger,
                decision.snapshot_id,
                decision.status,
                if decision.verdict.is_empty() {
                    "-"
                } else {
                    &decision.verdict
                },
                if decision.applied_event.is_empty() {
                    "-"
                } else {
                    &decision.applied_event
                },
                decision.usage_input,
                decision.usage_output,
                decision.reason
            ));
            if !decision.parse_error.is_empty() {
                out.push_str(&format!("    error: {}\n", decision.parse_error));
            }
        }
    }
    if !inspection.attempts.is_empty() {
        out.push_str("\n## Attempts\n");
        for attempt in &inspection.attempts {
            out.push_str(&format!(
                "- {} task={} worker={} status={} chars={} reason={}\n",
                attempt.id,
                attempt.task_id,
                attempt.worker_id,
                attempt.status,
                attempt.output_chars,
                attempt.reason
            ));
        }
    }
    if !inspection.reservations.is_empty() {
        out.push_str("\n## Reservations\n");
        for reservation in &inspection.reservations {
            out.push_str(&format!(
                "- {} {} requests={} status={}\n",
                reservation.kind, reservation.reference, reservation.requests, reservation.status
            ));
        }
    }
    if !inspection.usage.is_empty() {
        out.push_str("\n## Usage\n");
        for event in &inspection.usage {
            out.push_str(&format!(
                "- {} {} model={} input={} output={}\n",
                event.session_id, event.kind, event.model, event.input, event.output
            ));
        }
    }
    out
}
