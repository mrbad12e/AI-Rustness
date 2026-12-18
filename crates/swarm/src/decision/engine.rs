//! Decision-enabled sequential driver.
//!
//! Worker attempts are factual: a successful turn moves a task to
//! `AwaitingReview`, never straight to `Completed`. The host-selected decision
//! model reviews the bounded snapshot and may accept the result, request a bounded
//! revision, fail the run or finish it with a synthesized answer. Dependents are
//! released only after acceptance.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Context, Result};
use chat::ChatObserver;
use chat_protocol::TokenUsage;
use reqwest::Client;
use store::{AttemptStatus, RequestKind, Store, SwarmStatus, TaskStatus, WorkerStatus};

use crate::limits::Limits;
use crate::run::{Finished, cancel_run};
use crate::scheduler::{RunOutcome, decide};
use crate::worker::run_attempt;

use super::action::{DecisionAction, DecisionReply, validate_run_references};
use super::context;
use super::endpoint::DecisionEndpointResolver;
use super::model;
use super::settings::DecisionSettings;
use super::trigger::{self, TriggerCandidate, TriggerKind};

/// Hard bound on correction turns for one decision point.
const MAX_CORRECTIONS: u32 = 2;

/// The decision layer supplied by the host.
pub struct DecisionLayer<'a> {
    pub settings: &'a DecisionSettings,
    pub resolver: &'a dyn DecisionEndpointResolver,
}

enum ActionOutcome {
    Accepted,
    Revision {
        task_id: String,
        instructions: String,
    },
    Fail {
        explanation: String,
    },
    Finish {
        answer: String,
    },
    /// The decision point could not produce a valid action within its bounds.
    Stop {
        reason: String,
    },
}

/// Drives a run whose task results require decision before acceptance.
#[allow(clippy::too_many_arguments)]
pub async fn drive_decided(
    client: &Client,
    store: &mut Store,
    layer: &DecisionLayer<'_>,
    root: &store::Session,
    run_id: &str,
    project_root: &str,
    goal: &str,
    limits: &Limits,
    observer: &mut dyn ChatObserver,
    cancel: &chat::CancelToken,
) -> Result<Finished> {
    layer
        .settings
        .validate()
        .context("validating decision settings")?;
    limits
        .validate_decision_settings(
            layer.settings.max_rounds,
            layer.settings.max_replans,
            layer.settings.max_retries_per_task,
        )
        .context("validating decision limits")?;
    let selection = layer
        .settings
        .selection(root)
        .context("selecting the decision endpoint")?;
    // Fail before any worker starts when the endpoint cannot be resolved.
    let resolved = layer
        .resolver
        .resolve(&selection)
        .context("resolving the decision endpoint")?;
    if resolved.session.provider != selection.provider || resolved.session.model != selection.model
    {
        anyhow::bail!("resolver changed the configured decision endpoint");
    }
    if resolved.api_key.is_empty() {
        anyhow::bail!("decision endpoint has no credential");
    }
    let run = store
        .get_run(run_id)?
        .ok_or_else(|| anyhow::anyhow!("run {run_id} does not exist"))?;
    let usage_session = run.orchestrator_session_id.clone();

    let plan: Vec<(String, String)> = {
        let tasks = store.list_tasks(run_id)?;
        let total = tasks.len();
        tasks
            .into_iter()
            .enumerate()
            .map(|(index, task)| (task.id, task_label(index + 1, total, &task.title)))
            .collect()
    };

    let mut reports: HashMap<String, String> = HashMap::new();
    let mut task_ids: Vec<String> = Vec::new();
    let mut feedback: HashMap<String, String> = HashMap::new();
    let mut decisions_used: u32 = 0;
    let mut seen_triggers: BTreeSet<(String, i64)> = BTreeSet::new();

    for _ in 0..10_000 {
        if cancel.is_cancelled() {
            cancel_run(store, run_id)?;
            return Ok(Finished {
                outcome: RunOutcome::Cancelled,
                task_ids,
                reports: Vec::new(),
                answer: String::new(),
            });
        }
        if decisions_used >= layer.settings.max_rounds {
            let reason = format!(
                "decision round limit ({}) reached; stopping with preserved reports",
                layer.settings.max_rounds
            );
            finish_run(store, run_id, RunOutcome::Failed, &reason)?;
            return Ok(Finished {
                outcome: RunOutcome::Failed,
                reports: ordered_reports(&task_ids, &reports),
                task_ids,
                answer: reason,
            });
        }

        let decision = decide(store, run_id, limits).context("deciding the next step")?;
        let mut did_work = false;

        for start in decision.starts {
            did_work = true;
            if !task_ids.contains(&start.task.id) {
                task_ids.push(start.task.id.clone());
            }
            let label = label_for(&plan, &start.task.id, &start.task.title);
            begin_task(observer, &label);
            let resume = feedback.remove(&start.task.id);
            let handoff = super::evidence::dependency_packet(store, run_id, &start.task)?;
            let outcome = run_attempt(
                client,
                store,
                run_id,
                project_root,
                &start.task,
                &start.worker.id,
                &start.attempt.id,
                resume.as_deref(),
                (!handoff.is_empty()).then_some(handoff.as_str()),
                limits,
                observer,
                cancel,
            )
            .await;
            observer.attribution_end();
            let outcome = outcome.with_context(|| format!("running task {}", start.task.id))?;
            let report = if outcome.report.is_empty() {
                outcome.reason.clone()
            } else {
                outcome.report.clone()
            };
            reports.insert(start.task.id.clone(), report);
            record_factual(
                store,
                run_id,
                &start.task.id,
                &start.worker.id,
                &start.attempt.id,
                &outcome,
            )?;
            if outcome.status == AttemptStatus::Cancelled || cancel.is_cancelled() {
                cancel_run(store, run_id)?;
                return Ok(Finished {
                    outcome: RunOutcome::Cancelled,
                    reports: ordered_reports(&task_ids, &reports),
                    task_ids,
                    answer: String::new(),
                });
            }
            if outcome.status == AttemptStatus::Sleeping {
                continue;
            }
            let trigger = if outcome.status == AttemptStatus::Completed {
                TriggerKind::ResultReview
            } else {
                TriggerKind::FailureReview
            };
            decisions_used += 1;
            let event_id = format!("attempt:{}", start.attempt.id);
            if trigger::select(
                [TriggerCandidate {
                    kind: trigger,
                    event_id,
                    revision: store.run_revision(run_id).unwrap_or_default(),
                    task_id: Some(start.task.id.clone()),
                }],
                &mut seen_triggers,
            )
            .is_none()
            {
                continue;
            }
            let outcome = decide_turn(
                client,
                store,
                layer,
                root,
                &usage_session,
                run_id,
                goal,
                limits,
                trigger.as_str(),
                Some(&start.task.id),
                &selection,
                cancel,
            )
            .await;
            match outcome {
                ActionOutcome::Accepted => {}
                ActionOutcome::Revision {
                    task_id,
                    instructions,
                } => {
                    feedback.insert(task_id, instructions);
                }
                ActionOutcome::Fail { explanation } => {
                    finish_run(store, run_id, RunOutcome::Failed, &explanation)?;
                    return Ok(Finished {
                        outcome: RunOutcome::Failed,
                        reports: ordered_reports(&task_ids, &reports),
                        task_ids,
                        answer: explanation,
                    });
                }
                ActionOutcome::Finish { answer } => {
                    finish_run(store, run_id, RunOutcome::Completed, &answer)?;
                    return Ok(Finished {
                        outcome: RunOutcome::Completed,
                        reports: ordered_reports(&task_ids, &reports),
                        task_ids,
                        answer,
                    });
                }
                ActionOutcome::Stop { reason } => {
                    finish_run(store, run_id, RunOutcome::Failed, &reason)?;
                    return Ok(Finished {
                        outcome: RunOutcome::Failed,
                        reports: ordered_reports(&task_ids, &reports),
                        task_ids,
                        answer: reason,
                    });
                }
            }
        }

        for wake in decision.wakes {
            did_work = true;
            if !task_ids.contains(&wake.task.id) {
                task_ids.push(wake.task.id.clone());
            }
            let label = format!(
                "{} (resuming: {})",
                label_for(&plan, &wake.task.id, &wake.task.title),
                wake.reason
            );
            begin_task(observer, &label);
            let handoff = super::evidence::dependency_packet(store, run_id, &wake.task)?;
            let outcome = run_attempt(
                client,
                store,
                run_id,
                project_root,
                &wake.task,
                &wake.worker.id,
                &wake.attempt.id,
                Some(&wake.reason),
                (!handoff.is_empty()).then_some(handoff.as_str()),
                limits,
                observer,
                cancel,
            )
            .await;
            observer.attribution_end();
            let outcome = outcome.with_context(|| format!("resuming task {}", wake.task.id))?;
            let report = if outcome.report.is_empty() {
                outcome.reason.clone()
            } else {
                outcome.report.clone()
            };
            reports.insert(wake.task.id.clone(), report);
            record_factual(
                store,
                run_id,
                &wake.task.id,
                &wake.worker.id,
                &wake.attempt.id,
                &outcome,
            )?;
            if outcome.status == AttemptStatus::Cancelled || cancel.is_cancelled() {
                cancel_run(store, run_id)?;
                return Ok(Finished {
                    outcome: RunOutcome::Cancelled,
                    reports: ordered_reports(&task_ids, &reports),
                    task_ids,
                    answer: String::new(),
                });
            }
            if outcome.status == AttemptStatus::Sleeping {
                continue;
            }
            let trigger = if outcome.status == AttemptStatus::Completed {
                TriggerKind::ResultReview
            } else {
                TriggerKind::FailureReview
            };
            decisions_used += 1;
            let event_id = format!("attempt:{}", wake.attempt.id);
            if trigger::select(
                [TriggerCandidate {
                    kind: trigger,
                    event_id,
                    revision: store.run_revision(run_id).unwrap_or_default(),
                    task_id: Some(wake.task.id.clone()),
                }],
                &mut seen_triggers,
            )
            .is_none()
            {
                continue;
            }
            let result = decide_turn(
                client,
                store,
                layer,
                root,
                &usage_session,
                run_id,
                goal,
                limits,
                trigger.as_str(),
                Some(&wake.task.id),
                &selection,
                cancel,
            )
            .await;
            match result {
                ActionOutcome::Accepted => {}
                ActionOutcome::Revision {
                    task_id,
                    instructions,
                } => {
                    feedback.insert(task_id, instructions);
                }
                ActionOutcome::Fail { explanation } => {
                    finish_run(store, run_id, RunOutcome::Failed, &explanation)?;
                    return Ok(Finished {
                        outcome: RunOutcome::Failed,
                        reports: ordered_reports(&task_ids, &reports),
                        task_ids,
                        answer: explanation,
                    });
                }
                ActionOutcome::Finish { answer } => {
                    finish_run(store, run_id, RunOutcome::Completed, &answer)?;
                    return Ok(Finished {
                        outcome: RunOutcome::Completed,
                        reports: ordered_reports(&task_ids, &reports),
                        task_ids,
                        answer,
                    });
                }
                ActionOutcome::Stop { reason } => {
                    finish_run(store, run_id, RunOutcome::Failed, &reason)?;
                    return Ok(Finished {
                        outcome: RunOutcome::Failed,
                        reports: ordered_reports(&task_ids, &reports),
                        task_ids,
                        answer: reason,
                    });
                }
            }
        }

        if let Some(outcome) = decision.finished {
            if outcome == RunOutcome::Completed && !did_work {
                // Synthesis: the decision endpoint signs off the final answer.
                let trigger = TriggerKind::Synthesis;
                let event_id = "plan-exhaustion".to_string();
                let revision = store.run_revision(run_id).unwrap_or_default();
                if trigger::select(
                    [TriggerCandidate {
                        kind: trigger,
                        event_id,
                        revision,
                        task_id: None,
                    }],
                    &mut seen_triggers,
                )
                .is_none()
                {
                    continue;
                }
                let result = decide_turn(
                    client,
                    store,
                    layer,
                    root,
                    &usage_session,
                    run_id,
                    goal,
                    limits,
                    trigger.as_str(),
                    None,
                    &selection,
                    cancel,
                )
                .await;
                let (final_outcome, answer) = match result {
                    ActionOutcome::Finish { answer } => (RunOutcome::Completed, answer),
                    ActionOutcome::Fail { explanation } => (RunOutcome::Failed, explanation),
                    ActionOutcome::Stop { reason } => (RunOutcome::Failed, reason),
                    ActionOutcome::Accepted | ActionOutcome::Revision { .. } => (
                        RunOutcome::Failed,
                        "decision model returned a non-terminal action while finishing".to_string(),
                    ),
                };
                finish_run(store, run_id, final_outcome, &answer)?;
                return Ok(Finished {
                    outcome: final_outcome,
                    reports: ordered_reports(&task_ids, &reports),
                    task_ids,
                    answer,
                });
            }
            finish_run(store, run_id, outcome, "")?;
            return Ok(Finished {
                outcome,
                reports: ordered_reports(&task_ids, &reports),
                task_ids,
                answer: String::new(),
            });
        }

        if !did_work {
            // A task left awaiting review (for example after a restart) needs a
            // decision rather than a blocked error.
            let pending = store
                .list_tasks(run_id)?
                .into_iter()
                .find(|task| task.status == TaskStatus::AwaitingReview);
            if let Some(task) = pending {
                decisions_used += 1;
                let trigger = TriggerKind::ResultReview;
                let event_id = format!("pending-review:{}", task.id);
                let revision = store.run_revision(run_id).unwrap_or_default();
                if trigger::select(
                    [TriggerCandidate {
                        kind: trigger,
                        event_id,
                        revision,
                        task_id: Some(task.id.clone()),
                    }],
                    &mut seen_triggers,
                )
                .is_none()
                {
                    continue;
                }
                let result = decide_turn(
                    client,
                    store,
                    layer,
                    root,
                    &usage_session,
                    run_id,
                    goal,
                    limits,
                    trigger.as_str(),
                    Some(&task.id),
                    &selection,
                    cancel,
                )
                .await;
                match result {
                    ActionOutcome::Accepted => continue,
                    ActionOutcome::Revision {
                        task_id,
                        instructions,
                    } => {
                        feedback.insert(task_id, instructions);
                        continue;
                    }
                    ActionOutcome::Fail { explanation } => {
                        finish_run(store, run_id, RunOutcome::Failed, &explanation)?;
                        return Ok(Finished {
                            outcome: RunOutcome::Failed,
                            reports: ordered_reports(&task_ids, &reports),
                            task_ids,
                            answer: explanation,
                        });
                    }
                    ActionOutcome::Finish { answer } => {
                        finish_run(store, run_id, RunOutcome::Completed, &answer)?;
                        return Ok(Finished {
                            outcome: RunOutcome::Completed,
                            reports: ordered_reports(&task_ids, &reports),
                            task_ids,
                            answer,
                        });
                    }
                    ActionOutcome::Stop { reason } => {
                        finish_run(store, run_id, RunOutcome::Failed, &reason)?;
                        return Ok(Finished {
                            outcome: RunOutcome::Failed,
                            reports: ordered_reports(&task_ids, &reports),
                            task_ids,
                            answer: reason,
                        });
                    }
                }
            }
            let sleeping = !store
                .attempts_with_status(run_id, AttemptStatus::Sleeping)?
                .is_empty();
            if sleeping {
                return Ok(Finished {
                    outcome: RunOutcome::Waiting,
                    reports: ordered_reports(&task_ids, &reports),
                    task_ids,
                    answer: String::new(),
                });
            }
            let blocked: Vec<String> = decision
                .blocked
                .iter()
                .map(|(task, reason)| format!("{task}: {reason}"))
                .collect();
            anyhow::bail!(
                "run {run_id} is blocked: nothing started and nothing finished ({})",
                blocked.join("; ")
            );
        }
    }
    anyhow::bail!("run {run_id} did not settle within its scheduler budget")
}

/// One decision turn: snapshot, model proposal, validation, correction and apply.
#[allow(clippy::too_many_arguments)]
async fn decide_turn(
    client: &Client,
    store: &mut Store,
    layer: &DecisionLayer<'_>,
    _root: &store::Session,
    usage_session: &str,
    run_id: &str,
    goal: &str,
    limits: &Limits,
    trigger: &str,
    focus_task: Option<&str>,
    selection: &super::endpoint::EndpointSelection,
    cancel: &chat::CancelToken,
) -> ActionOutcome {
    let mut correction: Option<String> = None;
    for attempt in 0..=MAX_CORRECTIONS {
        if cancel.is_cancelled() {
            return ActionOutcome::Stop {
                reason: "decision request cancelled".to_string(),
            };
        }
        let planned_round = match store.list_decisions(run_id) {
            Ok(rows) => rows.len() as i64 + 1,
            Err(error) => {
                return ActionOutcome::Stop {
                    reason: format!("reading decision rounds: {error:#}"),
                };
            }
        };
        let snapshot = match context::build(
            store,
            run_id,
            goal,
            trigger,
            focus_task,
            limits,
            layer.settings.max_retries_per_task,
            planned_round,
        ) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                return ActionOutcome::Stop {
                    reason: format!("building decision snapshot: {error:#}"),
                };
            }
        };
        let round = match store.begin_decision(
            run_id,
            trigger,
            &snapshot.id,
            &selection.provider,
            &selection.model,
        ) {
            Ok(round) => round,
            Err(error) => {
                return ActionOutcome::Stop {
                    reason: format!("recording pending decision: {error:#}"),
                };
            }
        };

        let proposed = model::propose(
            client,
            layer.resolver,
            selection,
            &snapshot.id,
            &snapshot.json,
            correction.as_deref(),
            layer.settings.wire(&selection.model),
            cancel,
        )
        .await;
        let response = match proposed {
            Ok(response) => response,
            Err(error) => {
                let message = format!("decision request failed: {error:#}");
                let _ = store.record_decision_response(run_id, round, "", &message, 0, 0);
                append_decision_event(store, run_id, round, trigger, "decision_failed", &message);
                return ActionOutcome::Stop { reason: message };
            }
        };
        let usage = response.usage;
        record_usage(store, usage_session, selection, usage);
        let (input, output) = usage
            .map(|usage| (usage.input as i64, usage.output as i64))
            .unwrap_or((0, 0));
        let reply = match response.reply {
            Ok(reply) => {
                let encoded = serde_json::to_string(&reply).unwrap_or_default();
                if let Err(error) =
                    store.record_decision_response(run_id, round, &encoded, "", input, output)
                {
                    return ActionOutcome::Stop {
                        reason: format!("recording decision response: {error:#}"),
                    };
                }
                reply
            }
            Err(message) => {
                if let Err(error) =
                    store.record_decision_response(run_id, round, "", &message, input, output)
                {
                    return ActionOutcome::Stop {
                        reason: format!("recording decision response: {error:#}"),
                    };
                }
                append_decision_event(store, run_id, round, trigger, "decision_failed", &message);
                if attempt < MAX_CORRECTIONS {
                    correction = Some(message);
                    continue;
                }
                return ActionOutcome::Stop {
                    reason: format!(
                        "decision model returned no parseable reply after {MAX_CORRECTIONS} correction(s): {message}"
                    ),
                };
            }
        };

        let pairs: Vec<(&str, &str)> = snapshot
            .task_attempts
            .iter()
            .map(|(task, attempt)| (task.as_str(), attempt.as_str()))
            .collect();
        let evidence_ids: Vec<&str> = snapshot.evidence_ids.iter().map(String::as_str).collect();
        let validation =
            validate_action(store, run_id, &reply, focus_task, layer.settings, trigger).and_then(
                |()| {
                    validate_run_references(&reply, &pairs, &evidence_ids)
                        .map_err(|error| format!("{error:#}"))
                },
            );
        if let Err(reason) = validation {
            let _ = store.record_decision_verdict(run_id, round, "rejected", &reason, "");
            append_decision_event(store, run_id, round, trigger, "decision_rejected", &reason);
            if attempt < MAX_CORRECTIONS {
                correction = Some(reason);
                continue;
            }
            return ActionOutcome::Stop {
                reason: format!(
                    "decision model returned no valid action after {MAX_CORRECTIONS} correction(s): {reason}"
                ),
            };
        }

        let applied = apply_action(
            store,
            run_id,
            round,
            trigger,
            &reply,
            layer.settings.max_retries_per_task,
        );
        match applied {
            Ok(outcome) => return outcome,
            Err(error) => {
                return ActionOutcome::Stop {
                    reason: format!("applying decision action: {error:#}"),
                };
            }
        }
    }
    ActionOutcome::Stop {
        reason: "decision model returned no valid action".to_string(),
    }
}

fn validate_action(
    store: &Store,
    run_id: &str,
    reply: &DecisionReply,
    focus_task: Option<&str>,
    settings: &DecisionSettings,
    trigger: &str,
) -> std::result::Result<(), String> {
    let latest_attempt = |task_id: &str| -> std::result::Result<String, String> {
        store
            .list_attempts(run_id)
            .map_err(|error| format!("{error:#}"))?
            .into_iter()
            .rev()
            .find(|attempt| attempt.task_id == task_id)
            .map(|attempt| attempt.id)
            .ok_or_else(|| format!("task {task_id} has no attempt"))
    };
    let retries_used = |task_id: &str| -> std::result::Result<u32, String> {
        let count = store
            .list_attempts(run_id)
            .map_err(|error| format!("{error:#}"))?
            .into_iter()
            .filter(|attempt| attempt.task_id == task_id)
            .count();
        Ok(count.saturating_sub(1) as u32)
    };

    match &reply.action {
        DecisionAction::AcceptResult {
            task_id,
            attempt_id,
            evidence_ids,
        } => {
            let task = store
                .get_task(run_id, task_id)
                .map_err(|error| format!("{error:#}"))?
                .ok_or_else(|| format!("decision references unknown task {task_id}"))?;
            if task.status != TaskStatus::AwaitingReview {
                return Err(format!(
                    "accept_result requires task {task_id} in awaiting_review, it is {}",
                    task.status
                ));
            }
            if focus_task.is_some_and(|focus| focus != task_id) {
                return Err(format!(
                    "accept_result acts on {task_id} but this decision point is {focus_task:?}"
                ));
            }
            if latest_attempt(task_id)? != *attempt_id {
                return Err(format!(
                    "accept_result must reference the current attempt {attempt_id} of {task_id}"
                ));
            }
            let attempt = store
                .get_attempt(attempt_id)
                .map_err(|error| format!("{error:#}"))?
                .ok_or_else(|| format!("unknown attempt {attempt_id}"))?;
            if attempt.status != AttemptStatus::Completed {
                return Err(format!(
                    "attempt {attempt_id} is {} and cannot be accepted as success",
                    attempt.status
                ));
            }
            let mut seen = 0usize;
            for id in evidence_ids {
                let entry = store
                    .get_evidence(run_id, id)
                    .map_err(|error| format!("{error:#}"))?
                    .ok_or_else(|| format!("unknown evidence {id}"))?;
                if entry.task_id != *task_id
                    || entry.attempt_id != *attempt_id
                    || entry.status != AttemptStatus::Completed.as_str()
                {
                    return Err(format!(
                        "evidence {id} does not belong to the successful attempt of {task_id}"
                    ));
                }
                if entry.superseded {
                    return Err(format!("evidence {id} is superseded"));
                }
                seen += 1;
            }
            if seen == 0 {
                return Err("accept_result requires evidence".to_string());
            }
        }
        DecisionAction::RequestRevision {
            task_id,
            attempt_id,
            ..
        } => {
            let task = store
                .get_task(run_id, task_id)
                .map_err(|error| format!("{error:#}"))?
                .ok_or_else(|| format!("decision references unknown task {task_id}"))?;
            if !matches!(task.status, TaskStatus::AwaitingReview | TaskStatus::Failed) {
                return Err(format!(
                    "request_revision requires a task awaiting review or failed, {task_id} is {}",
                    task.status
                ));
            }
            if focus_task.is_some_and(|focus| focus != task_id) {
                return Err(format!(
                    "request_revision acts on {task_id} but this decision point is {focus_task:?}"
                ));
            }
            if latest_attempt(task_id)? != *attempt_id {
                return Err(format!(
                    "request_revision must reference the current attempt {attempt_id} of {task_id}"
                ));
            }
            if task.status == TaskStatus::AwaitingReview
                && store
                    .get_attempt(attempt_id)
                    .map_err(|error| format!("{error:#}"))?
                    .map(|attempt| attempt.status)
                    != Some(AttemptStatus::Completed)
            {
                return Err(format!(
                    "request_revision references an attempt that did not complete"
                ));
            }
            if retries_used(task_id)? >= settings.max_retries_per_task {
                return Err(format!(
                    "task {task_id} has already used its {} revision budget",
                    settings.max_retries_per_task
                ));
            }
        }
        DecisionAction::Fail { .. } => {}
        DecisionAction::Finish { evidence_ids, .. } => {
            if trigger != "finish" {
                return Err("finish is only valid after all tasks are accepted".to_string());
            }
            let tasks = store
                .list_tasks(run_id)
                .map_err(|error| format!("{error:#}"))?;
            if tasks.is_empty() {
                return Err("finish requires at least one task".to_string());
            }
            for task in &tasks {
                if task.status != TaskStatus::Completed {
                    return Err(format!(
                        "finish is premature: task {} is {}",
                        task.id, task.status
                    ));
                }
            }
            let evidence = store
                .list_evidence(run_id)
                .map_err(|error| format!("{error:#}"))?;
            for task in &tasks {
                if !evidence
                    .iter()
                    .any(|entry| entry.task_id == task.id && entry.accepted && !entry.superseded)
                {
                    return Err(format!(
                        "finish requires accepted evidence for task {}",
                        task.id
                    ));
                }
            }
            if evidence_ids.is_empty() {
                return Err("finish requires at least one evidence reference".to_string());
            }
            for id in evidence_ids {
                let entry = evidence
                    .iter()
                    .find(|entry| entry.id == *id)
                    .ok_or_else(|| format!("finish references unknown evidence {id}"))?;
                if !entry.accepted || entry.superseded {
                    return Err(format!(
                        "finish references evidence {id} that is not accepted"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn apply_action(
    store: &mut Store,
    run_id: &str,
    round: i64,
    trigger: &str,
    reply: &DecisionReply,
    _max_retries: u32,
) -> Result<ActionOutcome> {
    let reason = reply.reason.clone();
    let outcome = match &reply.action {
        DecisionAction::AcceptResult {
            task_id,
            evidence_ids,
            ..
        } => {
            store.accept_evidence(run_id, task_id, evidence_ids)?;
            store.set_task_status(run_id, task_id, TaskStatus::Completed)?;
            store.record_decision_verdict(run_id, round, "accepted", &reason, "accept_result")?;
            append_action_event(
                store,
                run_id,
                round,
                trigger,
                "accept_result",
                task_id,
                serde_json::json!({ "reason": reason, "evidence_ids": evidence_ids }),
            )?;
            ActionOutcome::Accepted
        }
        DecisionAction::RequestRevision {
            task_id,
            instructions,
            ..
        } => {
            store.supersede_task_evidence(run_id, task_id)?;
            store.set_task_status(run_id, task_id, TaskStatus::Ready)?;
            store.record_decision_verdict(
                run_id,
                round,
                "accepted",
                &reason,
                "request_revision",
            )?;
            append_action_event(
                store,
                run_id,
                round,
                trigger,
                "request_revision",
                task_id,
                serde_json::json!({ "reason": reason, "instructions": instructions }),
            )?;
            ActionOutcome::Revision {
                task_id: task_id.clone(),
                instructions: instructions.clone(),
            }
        }
        DecisionAction::Fail {
            explanation,
            unresolved,
        } => {
            store.record_decision_verdict(run_id, round, "accepted", &reason, "fail")?;
            append_action_event(
                store,
                run_id,
                round,
                trigger,
                "fail",
                "",
                serde_json::json!({ "reason": reason, "explanation": explanation, "unresolved": unresolved }),
            )?;
            ActionOutcome::Fail {
                explanation: explanation.clone(),
            }
        }
        DecisionAction::Finish {
            answer,
            evidence_ids,
            limitations,
        } => {
            store.record_decision_verdict(run_id, round, "accepted", &reason, "finish")?;
            append_action_event(
                store,
                run_id,
                round,
                trigger,
                "finish",
                "",
                serde_json::json!({
                    "reason": reason,
                    "answer": answer,
                    "evidence_ids": evidence_ids,
                    "limitations": limitations,
                }),
            )?;
            ActionOutcome::Finish {
                answer: answer.clone(),
            }
        }
    };
    Ok(outcome)
}

/// Records an attempt's factual outcome and its evidence. A successful turn moves
/// the task to `AwaitingReview`, never straight to `Completed`.
#[allow(clippy::too_many_arguments)]
fn record_factual(
    store: &mut Store,
    run_id: &str,
    task_id: &str,
    worker_id: &str,
    attempt_id: &str,
    outcome: &crate::worker::AttemptOutcome,
) -> Result<()> {
    let (task_status, event_type) = match outcome.status {
        AttemptStatus::Completed => (TaskStatus::AwaitingReview, "attempt_completed"),
        AttemptStatus::Cancelled => (TaskStatus::Cancelled, "attempt_cancelled"),
        AttemptStatus::Sleeping => (TaskStatus::Running, "attempt_sleeping"),
        AttemptStatus::Failed | AttemptStatus::Running => (TaskStatus::Failed, "attempt_failed"),
    };
    store.set_task_status(run_id, task_id, task_status)?;
    store.append_event(
        run_id,
        task_id,
        worker_id,
        attempt_id,
        "coordinator",
        "driver",
        event_type,
        &serde_json::json!({
            "reason": outcome.reason,
            "report": crate::coordinator::clip(&outcome.report, 2_000),
        }),
    )?;
    if let Some(worker) = store.get_worker(worker_id)? {
        if worker.status == WorkerStatus::Running {
            store.set_worker_status(worker_id, WorkerStatus::Idle, "")?;
        }
    }
    if outcome.status == AttemptStatus::Completed || outcome.status == AttemptStatus::Failed {
        let id = format!("e-{task_id}-{attempt_id}");
        let status = if outcome.status == AttemptStatus::Completed {
            "completed"
        } else {
            "failed"
        };
        store.record_evidence(
            run_id,
            &id,
            task_id,
            attempt_id,
            status,
            &outcome.report,
            outcome.output_chars,
            false,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn append_action_event(
    store: &mut Store,
    run_id: &str,
    round: i64,
    trigger: &str,
    action: &str,
    task_id: &str,
    payload: serde_json::Value,
) -> Result<()> {
    store.append_event(
        run_id,
        task_id,
        "",
        "",
        "coordinator",
        "decision",
        "decision_applied",
        &serde_json::json!({
            "round": round,
            "trigger": trigger,
            "action": action,
            "detail": payload,
        }),
    )?;
    Ok(())
}

fn append_decision_event(
    store: &mut Store,
    run_id: &str,
    round: i64,
    trigger: &str,
    kind: &str,
    detail: &str,
) {
    let _ = store.append_event(
        run_id,
        "",
        "",
        "",
        "coordinator",
        "decision",
        kind,
        &serde_json::json!({ "round": round, "trigger": trigger, "detail": crate::coordinator::clip(detail, 2_000) }),
    );
}

fn record_usage(
    store: &Store,
    session_id: &str,
    selection: &super::endpoint::EndpointSelection,
    usage: Option<TokenUsage>,
) {
    let Some(usage) = usage else { return };
    if usage.input == 0 && usage.output == 0 {
        return;
    }
    if let Err(error) = store.record_usage(
        session_id,
        RequestKind::Swarm,
        &selection.model,
        usage.input,
        usage.output,
    ) {
        let _ = error;
    }
}

fn finish_run(store: &mut Store, run_id: &str, outcome: RunOutcome, answer: &str) -> Result<()> {
    for worker in store.list_workers(run_id)? {
        if !worker.status.is_terminal() {
            store.set_worker_status(&worker.id, WorkerStatus::Done, "")?;
        }
    }
    if let Some(run) = store.get_run(run_id)? {
        if !run.status.is_terminal() {
            let status = match outcome {
                RunOutcome::Completed => SwarmStatus::Completed,
                RunOutcome::Failed | RunOutcome::Waiting => SwarmStatus::Failed,
                RunOutcome::Cancelled => SwarmStatus::Cancelled,
            };
            if status == SwarmStatus::Cancelled && run.status == SwarmStatus::Active {
                store.set_run_status(run_id, SwarmStatus::Cancelling)?;
            }
            store.set_run_status(run_id, status)?;
        }
    }
    store.append_event(
        run_id,
        "",
        "",
        "",
        "coordinator",
        "driver",
        "run_finished",
        &serde_json::json!({
            "outcome": outcome.as_str(),
            "answer": crate::coordinator::clip(answer, 4_000),
        }),
    )?;
    Ok(())
}

fn ordered_reports(task_ids: &[String], reports: &HashMap<String, String>) -> Vec<String> {
    task_ids
        .iter()
        .map(|task| reports.get(task).cloned().unwrap_or_default())
        .collect()
}

fn task_label(index: usize, total: usize, title: &str) -> String {
    const MAX_TITLE_CHARS: usize = 60;
    let title = title.trim();
    let mut short: String = title.chars().take(MAX_TITLE_CHARS).collect();
    if short.chars().count() < title.chars().count() {
        short.push('\u{2026}');
    }
    format!("task {index}/{total} \u{b7} {short}")
}

fn label_for(plan: &[(String, String)], task_id: &str, title: &str) -> String {
    plan.iter()
        .find(|(id, _)| id == task_id)
        .map(|(_, label)| label.clone())
        .unwrap_or_else(|| format!("task \u{b7} {title}"))
}

fn begin_task(observer: &mut dyn ChatObserver, label: &str) {
    observer.info(label);
    observer.attribution(label);
}
