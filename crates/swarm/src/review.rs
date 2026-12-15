//! Interactive read-only review. The coordinator owns the only run row.
use anyhow::{Context, Result, ensure};
use chat::{CancelToken, ChatObserver};
use store::Store;

use crate::{Candidates, Limits, coordinator, drive};

#[derive(Debug, Clone)]
pub struct TaskReport {
    pub id: String,
    pub title: String,
    pub status: String,
    pub report: String,
}

#[derive(Debug, Clone)]
pub struct ReviewResult {
    pub run_id: String,
    pub outcome: String,
    pub tasks: Vec<TaskReport>,
}

/// Confirm the validated plan before admitting any worker. A negative response
/// cancels the run in the ledger, including its pending tasks.
///
/// `models` is the worker roster's `text` use case: provider → model ids the plan
/// may name, already filtered to providers this machine has saved. The orchestrator's
/// own provider is always offered, with any of its models, so a missing roster costs
/// the per-task model choice and not the run.
#[allow(clippy::too_many_arguments)]
pub async fn review(
    client: &reqwest::Client,
    store: &mut Store,
    session: &store::Session,
    api_key: &str,
    project_root: &str,
    goal: &str,
    models: &std::collections::BTreeMap<String, Vec<String>>,
    observer: &mut dyn ChatObserver,
    cancel: &CancelToken,
    confirm: impl AsyncFnOnce(String) -> bool,
) -> Result<ReviewResult> {
    ensure!(session.parent_id.is_empty(), "review requires a root session");
    ensure!(!goal.trim().is_empty(), "usage: @swarm-god <goal>");
    ensure!(!project_root.trim().is_empty(), "a review needs a project root");
    let limits = Limits::default();
    let mut providers: Vec<String> = models
        .keys()
        .filter(|provider| !provider.is_empty())
        .cloned()
        .collect();
    if !providers.iter().any(|provider| provider == &session.provider) {
        providers.push(session.provider.clone());
    }
    let request = coordinator::RunRequest {
        goal: goal.to_string(),
        owner_session_id: session.id.clone(),
        project_root: project_root.into(),
        limits,
        // The installed personas are what the plan may name. Advertising none made
        // `unknown-agent` refuse every named agent, so a task could never pick up
        // the rules `~/.agents/agents/<name>.json` carries. The roster's providers
        // and models are what let a plan choose a per-task endpoint at all.
        candidates: Candidates::new(providers, installed_agents()).with_models(models.clone()),
        orchestrator: session.clone(),
        api_key: api_key.to_string(),
    };
    let started = coordinator::start_with_policy(client, store, request, cancel, false)
        .await.context("planning swarm review")?;
    let run_id = started.id;
    let titles = started.plan.tasks.iter().map(|task| task.title.as_str()).collect::<Vec<_>>();
    let summary = format!("{} read-only task(s): {}", titles.len(), titles.join("; "));
    observer.info(&summary);
    let mut reports = std::collections::HashMap::new();
    let outcome = if cancel.is_cancelled() || !confirm(summary).await || cancel.is_cancelled() {
        crate::run::cancel_run(store, &run_id)?;
        crate::scheduler::RunOutcome::Cancelled
    } else {
        let finished = drive(client, store, &run_id, project_root, &limits, observer, cancel)
            .await.with_context(|| format!("driving run {run_id}"))?;
        reports.extend(finished.task_ids.into_iter().zip(finished.reports));
        finished.outcome
    };
    let mut tasks = Vec::new();
    for task in &started.plan.tasks {
        let row = store.get_task(&run_id, &task.id)?.context("missing planned task")?;
        tasks.push(TaskReport {
            id: task.id.clone(),
            title: task.title.clone(),
            status: row.status.as_str().to_string(),
            report: reports.remove(&task.id).unwrap_or_default(),
        });
    }
    Ok(ReviewResult { run_id, outcome: outcome.as_str().to_string(), tasks })
}

/// The installed agent names a plan may name, or none when the directory cannot be
/// read. Empty is the fail-closed answer: every named agent is then refused rather
/// than accepted without the rules it was supposed to bring.
fn installed_agents() -> Vec<String> {
    agents::AgentStore::open()
        .and_then(|store| store.list())
        .map(|agents| agents.into_iter().map(|agent| agent.name).collect())
        .unwrap_or_default()
}

pub fn render(result: &ReviewResult) -> String {
    let mut out = format!("swarm review {}: {}\n", result.run_id, result.outcome);
    for task in &result.tasks {
        out.push_str(&format!("\n## {}\nstatus: {}\n", task.title, task.status));
        if task.report.is_empty() {
            out.push_str("report: (no output)\n");
        } else {
            out.push_str("report:\n");
            out.push_str(&task.report);
            if !task.report.ends_with('\n') {
                out.push('\n');
            }
        }
    }
    out
}
