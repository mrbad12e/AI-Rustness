//! Swarm decision-engine persistence: bounded evidence, decision rounds and the
//! run revision a snapshot is tied to.

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::connection::Store;

/// One bounded evidence record produced by a task attempt.
#[derive(Debug, Clone)]
pub struct SwarmEvidence {
    pub id: String,
    pub run_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub status: String,
    pub content: String,
    pub output_chars: i64,
    pub clipped: bool,
    pub accepted: bool,
    pub superseded: bool,
    pub created_at: String,
}

/// One persisted decision round.
#[derive(Debug, Clone)]
pub struct SwarmDecision {
    pub run_id: String,
    pub round: i64,
    pub trigger: String,
    pub snapshot_id: String,
    pub provider: String,
    pub model: String,
    pub status: String,
    pub proposal_json: String,
    pub parse_error: String,
    pub verdict: String,
    pub reason: String,
    pub applied_event: String,
    pub usage_input: i64,
    pub usage_output: i64,
    pub created_at: String,
    pub updated_at: String,
}

fn evidence_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SwarmEvidence> {
    Ok(SwarmEvidence {
        id: row.get(0)?,
        run_id: row.get(1)?,
        task_id: row.get(2)?,
        attempt_id: row.get(3)?,
        status: row.get(4)?,
        content: row.get(5)?,
        output_chars: row.get(6)?,
        clipped: row.get::<_, i64>(7)? != 0,
        accepted: row.get::<_, i64>(8)? != 0,
        superseded: row.get::<_, i64>(9)? != 0,
        created_at: row.get(10)?,
    })
}

const EVIDENCE_COLUMNS: &str = "id, run_id, task_id, attempt_id, status, content, output_chars, clipped, accepted, \
     superseded, created_at";

const DECISION_COLUMNS: &str = "run_id, round, trigger, snapshot_id, provider, model, status, proposal_json, parse_error, \
     verdict, reason, applied_event, usage_input, usage_output, created_at, updated_at";

fn decision_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SwarmDecision> {
    Ok(SwarmDecision {
        run_id: row.get(0)?,
        round: row.get(1)?,
        trigger: row.get(2)?,
        snapshot_id: row.get(3)?,
        provider: row.get(4)?,
        model: row.get(5)?,
        status: row.get(6)?,
        proposal_json: row.get(7)?,
        parse_error: row.get(8)?,
        verdict: row.get(9)?,
        reason: row.get(10)?,
        applied_event: row.get(11)?,
        usage_input: row.get(12)?,
        usage_output: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
    })
}

impl Store {
    /// The run's current revision (`0` for a run written before the decision engine).
    pub fn run_revision(&self, run_id: &str) -> Result<i64> {
        self.conn
            .query_row(
                "SELECT revision FROM swarm_runs WHERE id = ?1",
                params![run_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("run {run_id} does not exist"))
    }

    /// Stores one evidence record and returns it.
    #[allow(clippy::too_many_arguments)]
    pub fn record_evidence(
        &mut self,
        run_id: &str,
        id: &str,
        task_id: &str,
        attempt_id: &str,
        status: &str,
        content: &str,
        output_chars: i64,
        clipped: bool,
    ) -> Result<SwarmEvidence> {
        ensure!(!id.trim().is_empty(), "an evidence id is empty");
        self.conn
            .execute(
                "INSERT INTO swarm_evidence
                 (id, run_id, task_id, attempt_id, status, content, output_chars, clipped)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id,
                    run_id,
                    task_id,
                    attempt_id,
                    status,
                    content,
                    output_chars,
                    i64::from(clipped),
                ],
            )
            .with_context(|| format!("recording evidence {id} for run {run_id}"))?;
        self.get_evidence(run_id, id)?
            .ok_or_else(|| anyhow::anyhow!("evidence {id} disappeared after insert"))
    }

    pub fn get_evidence(&self, run_id: &str, id: &str) -> Result<Option<SwarmEvidence>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {EVIDENCE_COLUMNS} FROM swarm_evidence
                     WHERE run_id = ?1 AND id = ?2"
                ),
                params![run_id, id],
                evidence_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// The run's evidence, oldest first.
    pub fn list_evidence(&self, run_id: &str) -> Result<Vec<SwarmEvidence>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {EVIDENCE_COLUMNS} FROM swarm_evidence
             WHERE run_id = ?1 ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map(params![run_id], evidence_from_row)?;
        let mut evidence = Vec::new();
        for row in rows {
            evidence.push(row.context("reading swarm evidence")?);
        }
        Ok(evidence)
    }

    /// Marks accepted evidence and supersedes the task's other unaccepted evidence.
    pub fn accept_evidence(&mut self, run_id: &str, task_id: &str, ids: &[String]) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting accept_evidence transaction")?;
        tx.execute(
            "UPDATE swarm_evidence SET superseded = 1
             WHERE run_id = ?1 AND task_id = ?2 AND accepted = 0 AND superseded = 0
               AND id NOT IN (SELECT value FROM json_each(?3))",
            params![run_id, task_id, serde_json::to_string(ids)?],
        )?;
        let mut updated = 0usize;
        for id in ids {
            updated += tx
                .execute(
                    "UPDATE swarm_evidence SET accepted = 1, superseded = 0
                     WHERE run_id = ?1 AND id = ?2 AND task_id = ?3",
                    params![run_id, id, task_id],
                )
                .with_context(|| format!("accepting evidence {id}"))?;
        }
        ensure!(
            updated == ids.len(),
            "accepted evidence does not belong to task {task_id}"
        );
        tx.commit()?;
        Ok(())
    }

    /// Marks every unaccepted, not-yet-superseded evidence of a task as superseded.
    pub fn supersede_task_evidence(&mut self, run_id: &str, task_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE swarm_evidence SET superseded = 1
             WHERE run_id = ?1 AND task_id = ?2 AND accepted = 0 AND superseded = 0",
            params![run_id, task_id],
        )?;
        Ok(())
    }

    /// Reserves the next decision round for a run before provider I/O.
    pub fn begin_decision(
        &mut self,
        run_id: &str,
        trigger: &str,
        snapshot_id: &str,
        provider: &str,
        model: &str,
    ) -> Result<i64> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting begin_decision transaction")?;
        let round: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(round), 0) + 1 FROM swarm_decisions WHERE run_id = ?1",
                params![run_id],
                |row| row.get(0),
            )
            .context("allocating decision round")?;
        tx.execute(
            "INSERT INTO swarm_decisions
             (run_id, round, trigger, snapshot_id, provider, model, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending')",
            params![run_id, round, trigger, snapshot_id, provider, model],
        )
        .with_context(|| format!("recording pending decision {round}"))?;
        tx.commit()?;
        Ok(round)
    }

    /// Records the model's reply (or parse failure) and its usage after I/O.
    pub fn record_decision_response(
        &mut self,
        run_id: &str,
        round: i64,
        proposal_json: &str,
        parse_error: &str,
        usage_input: i64,
        usage_output: i64,
    ) -> Result<()> {
        let status = if parse_error.is_empty() {
            "decoded"
        } else {
            "error"
        };
        let changed = self.conn.execute(
            "UPDATE swarm_decisions
             SET proposal_json = ?3, parse_error = ?4, usage_input = ?5,
                 usage_output = ?6, status = ?7,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE run_id = ?1 AND round = ?2",
            params![
                run_id,
                round,
                proposal_json,
                parse_error,
                usage_input,
                usage_output,
                status,
            ],
        )?;
        ensure!(changed == 1, "decision {round} does not exist");
        Ok(())
    }

    /// Records a validated/rejected verdict and advances the run revision.
    pub fn record_decision_verdict(
        &mut self,
        run_id: &str,
        round: i64,
        verdict: &str,
        reason: &str,
        applied_event: &str,
    ) -> Result<i64> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting record_decision_verdict transaction")?;
        let changed = tx.execute(
            "UPDATE swarm_decisions
             SET verdict = ?3, reason = ?4, applied_event = ?5,
                 status = CASE WHEN ?3 = 'rejected' THEN 'rejected' ELSE 'applied' END,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE run_id = ?1 AND round = ?2",
            params![run_id, round, verdict, reason, applied_event],
        )?;
        ensure!(changed == 1, "decision {round} does not exist");
        if verdict != "rejected" {
            tx.execute(
                "UPDATE swarm_runs
                 SET revision = revision + 1,
                     updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 WHERE id = ?1",
                params![run_id],
            )?;
        }
        let revision: i64 = tx
            .query_row(
                "SELECT revision FROM swarm_runs WHERE id = ?1",
                params![run_id],
                |row| row.get(0),
            )
            .context("reading the advanced run revision")?;
        tx.commit()?;
        Ok(revision)
    }

    /// The run's decision rounds, oldest first.
    pub fn list_decisions(&self, run_id: &str) -> Result<Vec<SwarmDecision>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {DECISION_COLUMNS} FROM swarm_decisions
             WHERE run_id = ?1 ORDER BY round"
        ))?;
        let rows = stmt.query_map(params![run_id], decision_from_row)?;
        let mut decisions = Vec::new();
        for row in rows {
            decisions.push(row.context("reading swarm decision")?);
        }
        Ok(decisions)
    }
}
