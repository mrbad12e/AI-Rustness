//! Versioned, strict wire contract for one coordinator decision per model turn.

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub const CURRENT_VERSION: u32 = 1;
pub const MAX_REASON_CHARS: usize = 1_000;
pub const MAX_INSTRUCTIONS_CHARS: usize = 4_000;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DecisionReply {
    pub version: u32,
    pub snapshot_id: String,
    pub reason: String,
    pub action: DecisionAction,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DecisionAction {
    AcceptResult {
        task_id: String,
        attempt_id: String,
        evidence_ids: Vec<String>,
    },
    RequestRevision {
        task_id: String,
        attempt_id: String,
        instructions: String,
    },
    Fail {
        explanation: String,
        unresolved: Vec<String>,
    },
    Finish {
        answer: String,
        evidence_ids: Vec<String>,
        limitations: Vec<String>,
    },
}

impl DecisionReply {
    /// Parse a bounded JSON payload and reject unsupported/stale/malformed protocol data.
    pub fn parse(input: &str, expected_snapshot_id: &str) -> Result<Self> {
        ensure!(input.len() <= 16_384, "decision reply exceeds 16384 bytes");
        let reply: Self = serde_json::from_str(input)?;
        ensure!(
            reply.version == CURRENT_VERSION,
            "unsupported decision protocol version {}",
            reply.version
        );
        ensure!(
            reply.snapshot_id == expected_snapshot_id,
            "stale decision snapshot"
        );
        ensure!(
            !reply.snapshot_id.is_empty() && reply.snapshot_id.len() <= 128,
            "invalid snapshot_id"
        );
        ensure!(
            !reply.reason.trim().is_empty(),
            "decision reason must not be empty"
        );
        ensure!(
            reply.reason.chars().count() <= MAX_REASON_CHARS,
            "decision reason is too long"
        );
        match &reply.action {
            DecisionAction::AcceptResult {
                task_id,
                attempt_id,
                evidence_ids,
            } => {
                validate_id(task_id, "task_id")?;
                validate_id(attempt_id, "attempt_id")?;
                ensure!(
                    !evidence_ids.is_empty() && evidence_ids.len() <= 64,
                    "accept_result requires 1..=64 evidence IDs"
                );
                for id in evidence_ids {
                    validate_id(id, "evidence_id")?;
                }
            }
            DecisionAction::RequestRevision {
                task_id,
                attempt_id,
                instructions,
            } => {
                validate_id(task_id, "task_id")?;
                validate_id(attempt_id, "attempt_id")?;
                ensure!(
                    !instructions.trim().is_empty()
                        && instructions.chars().count() <= MAX_INSTRUCTIONS_CHARS,
                    "revision instructions must be nonempty and at most 4000 characters"
                );
            }
            DecisionAction::Fail {
                explanation,
                unresolved,
            } => {
                ensure!(
                    !explanation.trim().is_empty()
                        && explanation.chars().count() <= MAX_INSTRUCTIONS_CHARS,
                    "failure explanation must be nonempty and at most 4000 characters"
                );
                ensure!(unresolved.len() <= 64, "too many unresolved items");
                for value in unresolved {
                    validate_text(value, "unresolved item", MAX_INSTRUCTIONS_CHARS)?;
                }
            }
            DecisionAction::Finish {
                answer,
                evidence_ids,
                limitations,
            } => {
                ensure!(
                    !answer.trim().is_empty() && answer.chars().count() <= MAX_INSTRUCTIONS_CHARS,
                    "finish answer must be nonempty and at most 4000 characters"
                );
                ensure!(
                    evidence_ids.len() <= 64 && limitations.len() <= 64,
                    "too many finish references or limitations"
                );
                for id in evidence_ids {
                    validate_id(id, "evidence_id")?;
                }
                for value in limitations {
                    validate_text(value, "limitation", MAX_INSTRUCTIONS_CHARS)?;
                }
            }
        }
        Ok(reply)
    }
}

fn validate_id(value: &str, name: &str) -> Result<()> {
    ensure!(!value.is_empty() && value.len() <= 128, "invalid {name}");
    ensure!(
        value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')),
        "invalid {name}"
    );
    Ok(())
}

fn validate_text(value: &str, name: &str, max: usize) -> Result<()> {
    ensure!(
        !value.trim().is_empty() && value.chars().count() <= max,
        "invalid {name}"
    );
    Ok(())
}

/// Check action references against the IDs visible in the immutable run snapshot.
pub fn validate_run_references(
    reply: &DecisionReply,
    task_attempts: &[(&str, &str)],
    evidence: &[&str],
) -> Result<()> {
    let check_task_attempt = |task: &str, attempt: &str| -> Result<()> {
        ensure!(
            task_attempts.contains(&(task, attempt)),
            "decision references a task/attempt pair outside this run: {task}/{attempt}"
        );
        Ok(())
    };
    match &reply.action {
        DecisionAction::AcceptResult {
            task_id,
            attempt_id,
            evidence_ids,
        } => {
            check_task_attempt(task_id, attempt_id)?;
            for id in evidence_ids {
                ensure!(
                    evidence.contains(&id.as_str()),
                    "decision references unknown evidence: {id}"
                );
            }
        }
        DecisionAction::RequestRevision {
            task_id,
            attempt_id,
            ..
        } => check_task_attempt(task_id, attempt_id)?,
        DecisionAction::Finish { evidence_ids, .. } => {
            for id in evidence_ids {
                ensure!(
                    evidence.contains(&id.as_str()),
                    "decision references unknown evidence: {id}"
                );
            }
        }
        DecisionAction::Fail { .. } => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(action: &str) -> Result<DecisionReply> {
        DecisionReply::parse(
            &format!(
                r#"{{"version":1,"snapshot_id":"s1","reason":"evidence reviewed","action":{action}}}"#
            ),
            "s1",
        )
    }

    #[test]
    fn parses_supported_actions_and_rejects_unknown_fields_versions_and_stale_snapshots() {
        let accepted = parse(
            r#"{"type":"accept_result","task_id":"t1","attempt_id":"a1","evidence_ids":["e1"]}"#,
        )
        .unwrap();
        assert!(matches!(
            accepted.action,
            DecisionAction::AcceptResult { .. }
        ));
        assert!(DecisionReply::parse(r#"{"version":1,"snapshot_id":"s1","reason":"x","action":{"type":"fail","explanation":"x","unresolved":[],"extra":1}}"#, "s1").is_err());
        assert!(DecisionReply::parse(r#"{"version":2,"snapshot_id":"s1","reason":"x","action":{"type":"fail","explanation":"x","unresolved":[]}}"#, "s1").is_err());
        assert!(DecisionReply::parse(r#"{"version":1,"snapshot_id":"s0","reason":"x","action":{"type":"fail","explanation":"x","unresolved":[]}}"#, "s1").is_err());
    }

    #[test]
    fn rejects_cross_run_ids_and_oversized_payloads() {
        let reply = parse(
            r#"{"type":"accept_result","task_id":"t2","attempt_id":"a1","evidence_ids":["e1"]}"#,
        )
        .unwrap();
        assert!(validate_run_references(&reply, &[("t1", "a1")], &["e1"]).is_err());
        assert!(DecisionReply::parse(&" ".repeat(16_385), "s1").is_err());
    }
}
