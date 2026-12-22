//! Immutable, bounded decision snapshots built from committed run state.

use anyhow::Result;
use serde_json::{Value, json};
use store::Store;

use crate::limits::Limits;

/// Maximum characters of one evidence excerpt in a snapshot.
pub const MAX_EVIDENCE_EXCERPT: usize = 4_000;
/// Maximum characters of the whole snapshot JSON.
pub const MAX_SNAPSHOT_CHARS: usize = 28_000;

/// A bounded snapshot of one decision point.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub id: String,
    pub json: String,
    /// Every task/attempt pair this run has, for reference validation.
    pub task_attempts: Vec<(String, String)>,
    /// Every evidence id visible in the snapshot.
    pub evidence_ids: Vec<String>,
}

impl Snapshot {
    /// The snapshot as a JSON value (for tests and assertions).
    pub fn value(&self) -> Value {
        serde_json::from_str(&self.json).unwrap_or(Value::Null)
    }
}

/// Build the snapshot for the next decision round.
///
/// Prefers current results and accepted evidence over old history; includes
/// explicit truncation markers and never raw transcripts or secrets.
pub fn build(
    store: &Store,
    run_id: &str,
    goal: &str,
    trigger: &str,
    focus_task: Option<&str>,
    limits: &Limits,
    max_retries_per_task: u32,
    round: i64,
) -> Result<Snapshot> {
    let revision = store.run_revision(run_id)?;
    let id = format!("r{revision}-d{round}");
    let tasks = store.list_tasks(run_id)?;
    let attempts = store.list_attempts(run_id)?;
    let evidence = store.list_evidence(run_id)?;

    let task_attempts: Vec<(String, String)> = attempts
        .iter()
        .map(|attempt| (attempt.task_id.clone(), attempt.id.clone()))
        .collect();
    let evidence_ids: Vec<String> = evidence.iter().map(|entry| entry.id.clone()).collect();

    let mut per_task_cap = MAX_EVIDENCE_EXCERPT;
    if evidence.len() > 1 {
        per_task_cap = per_task_cap.min((MAX_SNAPSHOT_CHARS / 2) / evidence.len());
    }
    let mut remaining_budget = MAX_SNAPSHOT_CHARS.saturating_sub(4_000);

    let evidence_values: Vec<Value> = evidence
        .iter()
        .map(|entry| {
            let (excerpt, marker) =
                clip_excerpt(&entry.content, per_task_cap.min(remaining_budget));
            remaining_budget = remaining_budget.saturating_sub(excerpt.chars().count());
            json!({
                "id": entry.id,
                "task_id": entry.task_id,
                "attempt_id": entry.attempt_id,
                "status": entry.status,
                "accepted": entry.accepted,
                "superseded": entry.superseded,
                "excerpt": excerpt,
                "truncation": marker,
            })
        })
        .collect();

    let task_values: Vec<Value> = tasks
        .iter()
        .map(|task| {
            let latest_attempt = attempts
                .iter()
                .rev()
                .find(|attempt| attempt.task_id == task.id)
                .map(|attempt| attempt.id.clone())
                .unwrap_or_default();
            let task_evidence: Vec<&String> = evidence
                .iter()
                .filter(|entry| entry.task_id == task.id && !entry.superseded)
                .map(|entry| &entry.id)
                .collect();
            let retries = attempts
                .iter()
                .filter(|attempt| attempt.task_id == task.id)
                .count()
                .saturating_sub(1) as u32;
            json!({
                "id": task.id,
                "title": task.title,
                "brief": task.brief,
                "acceptance": task.acceptance,
                "depends_on": task.depends_on,
                "status": task.status.as_str(),
                "latest_attempt_id": latest_attempt,
                "evidence_ids": task_evidence,
                "retries_used": retries,
                "retries_remaining": max_retries_per_task.saturating_sub(retries),
            })
        })
        .collect();

    let snapshot = json!({
        "snapshot_id": id,
        "run_revision": revision,
        "goal": goal,
        "trigger": trigger,
        "focus_task": focus_task,
        "limits": {
            "max_tasks": limits.max_tasks,
            "max_plans": limits.max_plans,
            "max_requests_total": limits.max_requests_total,
            "max_report_chars": limits.max_report_chars,
        },
        "tasks": task_values,
        "evidence": evidence_values,
        "actions": ["accept_result", "request_revision", "fail", "finish"],
    });

    let mut json = serde_json::to_string(&snapshot)?;
    if json.chars().count() > MAX_SNAPSHOT_CHARS {
        // Deterministic final cap: keep the prefix and announce the clip. The
        // snapshot stays valid JSON only when not clipped; callers treat a
        // clipped snapshot as truncated input for the model.
        let mut clipped: String = json.chars().take(MAX_SNAPSHOT_CHARS).collect();
        clipped.push_str("\n[snapshot truncated]");
        json = clipped;
    }

    Ok(Snapshot {
        id,
        json,
        task_attempts,
        evidence_ids,
    })
}

/// Clip text to `max` chars with an explicit truncation marker.
pub fn clip_excerpt(text: &str, max: usize) -> (String, Value) {
    let total = text.chars().count();
    if total <= max {
        return (text.to_string(), Value::Null);
    }
    let mut clipped: String = text.chars().take(max).collect();
    clipped.push_str(&format!(
        "\n[evidence truncated: {max} of {total} characters kept]"
    ));
    (clipped, json!({ "kept_chars": max, "total_chars": total }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipping_is_deterministic_and_marked() {
        let (text, marker) = clip_excerpt("abcdef", 3);
        assert_eq!(text, "abc\n[evidence truncated: 3 of 6 characters kept]");
        assert_eq!(marker["kept_chars"], 3);
        assert_eq!(marker["total_chars"], 6);
        let (short, marker) = clip_excerpt("abc", 3);
        assert_eq!(short, "abc");
        assert!(marker.is_null());
    }
}
