//! Swarm runtime persistence over SQLite: runs, events, mailbox messages,
//! and mailbox cursors.
//!
//! `SqliteMailbox` implements `mailbox::Mailbox` on top of `Store`, guarded by
//! `Arc<Mutex<Store>>` because `Store` is `Send + !Sync`. A mailbox is bound
//! to a single run at construction, which is how cross-run isolation is
//! achieved while keeping the `Mailbox` trait signature free of a run argument
//! (see [`mailbox::Mailbox`]). Two mailboxes for the same run should share one
//! `Arc<Mutex<Store>>` so they serialize on the same lock.

use std::sync::{Arc, Mutex};

use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use uuid::Uuid;

use crate::connection::Store;
use mailbox::{
    Actor, ActorKind, Cursor, DeliveryState, Envelope, MessageId, MessageKind, MessageReceipt,
    NewMessage, Recipient, RecipientKind, ReceiptStatus, RunId,
};

/// A SQLite-backed mailbox bound to one swarm run.
#[allow(dead_code)]
pub(crate) struct SqliteMailbox {
    pub(crate) store: Arc<Mutex<Store>>,
    pub(crate) run_id: RunId,
}

impl SqliteMailbox {
    #[allow(dead_code)]
    pub(crate) fn new(store: Store, run_id: RunId) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            run_id,
        }
    }
}

impl Clone for SqliteMailbox {
    fn clone(&self) -> Self {
        Self {
            store: Arc::clone(&self.store),
            run_id: self.run_id.clone(),
        }
    }
}

impl mailbox::Mailbox for SqliteMailbox {
    fn send(&self, actor: &Actor, message: NewMessage) -> Result<MessageReceipt> {
        mailbox::validate_message(&message)?;
        ensure!(
            message.run_id == self.run_id,
            "message run_id {} does not match this mailbox's run {}",
            message.run_id,
            self.run_id
        );

        let mut store = self
            .store
            .lock()
            .map_err(|e| anyhow::anyhow!("store lock poisoned: {e}"))?;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting send transaction")?;

        // The run must exist; reject cross-run or unknown-run addressing.
        let run_exists: bool = tx
            .query_row(
                "SELECT 1 FROM swarm_runs WHERE id = ?1",
                params![self.run_id.as_str()],
                |_| Ok(true),
            )
            .optional()?
            .is_some();
        ensure!(run_exists, "run {} does not exist", self.run_id);

        // Dedupe: an identical (run_id, message_id) returns the original
        // receipt without allocating a second recipient sequence.
        let existing: Option<i64> = tx
            .query_row(
                "SELECT recipient_seq FROM swarm_messages
                 WHERE run_id = ?1 AND message_id = ?2",
                params![self.run_id.as_str(), message.message_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(recipient_seq) = existing {
            tx.commit()?;
            return Ok(MessageReceipt {
                status: ReceiptStatus::Deduplicated,
                message_id: message.message_id.clone(),
                recipient_seq: Some(recipient_seq),
            });
        }

        // Allocate a monotonic recipient sequence per (run, recipient).
        let recipient_seq: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(recipient_seq), 0) + 1 FROM swarm_messages
                 WHERE run_id = ?1 AND recipient_kind = ?2 AND recipient_id = ?3",
                params![
                    self.run_id.as_str(),
                    message.recipient.kind.to_string(),
                    message.recipient.id,
                ],
                |row| row.get(0),
            )
            .context("allocating recipient sequence")?;

        tx.execute(
            "INSERT INTO swarm_messages
             (message_id, run_id, task_id, worker_id, attempt_id,
              sender_kind, sender_id, recipient_kind, recipient_id,
              correlation_id, kind, payload_json, recipient_seq, delivery_state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'pending')",
            params![
                message.message_id.as_str(),
                self.run_id.as_str(),
                opt_str(message.task_id.as_ref().map(|t| t.as_str())),
                opt_str(message.worker_id.as_ref().map(|w| w.as_str())),
                opt_str(message.attempt_id.as_ref().map(|a| a.as_str())),
                actor.kind.to_string(),
                actor.id,
                message.recipient.kind.to_string(),
                message.recipient.id,
                opt_str(message.correlation_id.as_ref().map(|c| c.as_str())),
                message.kind.to_string(),
                serde_json::to_string(&message.payload)?,
                recipient_seq,
            ],
        )
        .context("inserting mailbox message")?;

        // Record the `message_accepted` event in the same transaction.
        let event_seq: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM swarm_events WHERE run_id = ?1",
                params![self.run_id.as_str()],
                |row| row.get(0),
            )
            .context("allocating event sequence")?;
        let event_id = Uuid::now_v7().to_string();
        tx.execute(
            "INSERT INTO swarm_events
             (id, run_id, seq, task_id, worker_id, attempt_id, actor_kind, actor_id,
              event_type, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'message_accepted', ?9)",
            params![
                event_id,
                self.run_id.as_str(),
                event_seq,
                opt_str(message.task_id.as_ref().map(|t| t.as_str())),
                opt_str(message.worker_id.as_ref().map(|w| w.as_str())),
                opt_str(message.attempt_id.as_ref().map(|a| a.as_str())),
                actor.kind.to_string(),
                actor.id,
                serde_json::to_string(&serde_json::json!({
                    "message_id": message.message_id.as_str(),
                    "recipient_seq": recipient_seq,
                }))?,
            ],
        )
        .context("inserting message_accepted event")?;

        tx.commit().context("committing send transaction")?;

        Ok(MessageReceipt {
            status: ReceiptStatus::Accepted,
            message_id: message.message_id.clone(),
            recipient_seq: Some(recipient_seq),
        })
    }

    fn receive(
        &self,
        recipient: &Recipient,
        after: Cursor,
        limit: usize,
    ) -> Result<Vec<Envelope>> {
        let store = self
            .store
            .lock()
            .map_err(|e| anyhow::anyhow!("store lock poisoned: {e}"))?;
        let mut stmt = store.conn.prepare(
            "SELECT message_id, run_id, task_id, worker_id, attempt_id,
                    sender_kind, sender_id, recipient_kind, recipient_id,
                    correlation_id, kind, payload_json, recipient_seq,
                    delivery_state, created_at
             FROM swarm_messages
             WHERE run_id = ?1 AND recipient_kind = ?2 AND recipient_id = ?3
               AND recipient_seq > ?4
             ORDER BY recipient_seq
             LIMIT ?5",
        )?;
        let rows = stmt.query_map(
            params![
                self.run_id.as_str(),
                recipient.kind.to_string(),
                recipient.id,
                after.seq(),
                limit as i64,
            ],
            |row| {
                Ok(Envelope {
                    message_id: MessageId::new(row.get::<_, String>(0)?)
                        .map_err(into_rusqlite)?,
                    run_id: RunId::new(row.get::<_, String>(1)?).map_err(into_rusqlite)?,
                    task_id: parse_optional_id(row.get(2)?, mailbox::TaskId::new)
                        .map_err(into_rusqlite)?,
                    worker_id: parse_optional_id(row.get(3)?, mailbox::WorkerId::new)
                        .map_err(into_rusqlite)?,
                    attempt_id: parse_optional_id(row.get(4)?, mailbox::AttemptId::new)
                        .map_err(into_rusqlite)?,
                    sender_kind: parse_actor_kind(row.get::<_, String>(5)?)
                        .map_err(into_rusqlite)?,
                    sender_id: row.get(6)?,
                    recipient_kind: parse_recipient_kind(row.get::<_, String>(7)?)
                        .map_err(into_rusqlite)?,
                    recipient_id: row.get(8)?,
                    correlation_id: parse_optional_id(row.get(9)?, mailbox::CorrelationId::new)
                        .map_err(into_rusqlite)?,
                    kind: parse_message_kind(row.get::<_, String>(10)?).map_err(into_rusqlite)?,
                    payload: serde_json::from_str(&row.get::<_, String>(11)?)
                        .context("decoding message payload")
                        .map_err(into_rusqlite)?,
                    recipient_seq: row.get(12)?,
                    delivery_state: parse_delivery_state(row.get::<_, String>(13)?)
                        .map_err(into_rusqlite)?,
                    created_at: row.get(14)?,
                })
            },
        )?;
        let mut envelopes = Vec::new();
        for row in rows {
            envelopes.push(row.context("reading mailbox envelope")?);
        }
        Ok(envelopes)
    }

    fn acknowledge(&self, recipient: &Recipient, through: Cursor) -> Result<()> {
        let mut store = self
            .store
            .lock()
            .map_err(|e| anyhow::anyhow!("store lock poisoned: {e}"))?;
        let tx = store.conn.transaction()?;
        tx.execute(
            "INSERT INTO swarm_mailbox_cursors
             (run_id, recipient_kind, recipient_id, cursor_seq, updated_at)
             VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
             ON CONFLICT(run_id, recipient_kind, recipient_id) DO UPDATE SET
                 cursor_seq = MAX(swarm_mailbox_cursors.cursor_seq, excluded.cursor_seq),
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
            params![
                self.run_id.as_str(),
                recipient.kind.to_string(),
                recipient.id,
                through.seq(),
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[allow(dead_code)]
fn parse_optional_id<T, F>(value: String, new: F) -> Result<Option<T>>
where
    F: Fn(String) -> Result<T>,
{
    if value.is_empty() {
        Ok(None)
    } else {
        new(value).map(Some)
    }
}

/// Wraps an `anyhow::Error` so it implements `std::error::Error` for
/// conversion into a `rusqlite::Error` inside `query_map` closures.
#[derive(Debug)]
struct AnyhowError(anyhow::Error);

impl std::fmt::Display for AnyhowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for AnyhowError {}

/// Converts an `anyhow::Error` into a `rusqlite::Error` so it can be propagated
/// with `?` inside a `query_map` closure.
fn into_rusqlite(error: anyhow::Error) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        Box::new(AnyhowError(error)),
    )
}

/// Renders an optional `&str` as a SQL text value (`""` when absent).
#[allow(dead_code)]
fn opt_str(id: Option<&str>) -> String {
    id.unwrap_or_default().to_string()
}

#[allow(dead_code)]
fn parse_actor_kind(value: String) -> Result<ActorKind> {
    value.parse::<ActorKind>().context("parsing actor kind")
}

#[allow(dead_code)]
fn parse_recipient_kind(value: String) -> Result<RecipientKind> {
    value.parse::<RecipientKind>().context("parsing recipient kind")
}

#[allow(dead_code)]
fn parse_message_kind(value: String) -> Result<MessageKind> {
    value.parse::<MessageKind>().context("parsing message kind")
}

#[allow(dead_code)]
fn parse_delivery_state(value: String) -> Result<DeliveryState> {
    value.parse::<DeliveryState>().context("parsing delivery state")
}

// --- Store-level swarm API --------------------------------------------------

/// One persisted swarm run.
#[derive(Debug, Clone)]
pub struct SwarmRun {
    pub id: String,
    pub owner_session_id: String,
    pub project_root: String,
    pub status: String,
    pub protocol_version: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// One persisted swarm event.
#[derive(Debug, Clone)]
pub struct SwarmEvent {
    pub id: String,
    pub run_id: String,
    pub seq: i64,
    pub task_id: String,
    pub worker_id: String,
    pub attempt_id: String,
    pub actor_kind: String,
    pub actor_id: String,
    pub event_type: String,
    pub payload_json: Value,
    pub created_at: String,
}

/// One persisted swarm mailbox message.
#[derive(Debug, Clone)]
pub struct SwarmMessage {
    pub id: i64,
    pub message_id: String,
    pub run_id: String,
    pub task_id: String,
    pub worker_id: String,
    pub attempt_id: String,
    pub sender_kind: String,
    pub sender_id: String,
    pub recipient_kind: String,
    pub recipient_id: String,
    pub correlation_id: String,
    pub kind: String,
    pub payload_json: Value,
    pub recipient_seq: i64,
    pub delivery_state: String,
    pub created_at: String,
}

impl Store {
    /// Creates a swarm run row. Returns an error if the run id already exists.
    pub fn create_run(
        &mut self,
        run_id: &str,
        owner_session_id: &str,
        project_root: &str,
        status: &str,
        protocol_version: i64,
    ) -> Result<SwarmRun> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO swarm_runs
             (id, owner_session_id, project_root, status, protocol_version)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![run_id, owner_session_id, project_root, status, protocol_version],
        )
        .with_context(|| format!("creating swarm run {run_id}"))?;
        tx.commit()?;
        self.fetch_run(run_id)?
            .ok_or_else(|| anyhow::anyhow!("run {run_id} disappeared after insert"))
    }

    /// Appends an event to a run under `BEGIN IMMEDIATE`, allocating a
    /// monotonic per-run sequence `COALESCE(MAX(seq), 0) + 1`. The `actor_kind`
    /// must be one of `user`, `orchestrator`, `worker`, `coordinator`, `system`
    /// and the payload is capped at 64 KB.
    pub fn append_event(
        &mut self,
        run_id: &str,
        task_id: &str,
        worker_id: &str,
        attempt_id: &str,
        actor_kind: &str,
        actor_id: &str,
        event_type: &str,
        payload: &Value,
    ) -> Result<SwarmEvent> {
        ensure!(
            matches!(
                actor_kind,
                "user" | "orchestrator" | "worker" | "coordinator" | "system"
            ),
            "invalid actor kind {actor_kind}"
        );
        let encoded = serde_json::to_string(payload)
            .with_context(|| format!("encoding event payload for {event_type}"))?;
        ensure!(
            encoded.len() <= mailbox::MAX_PAYLOAD_BYTES,
            "event payload exceeds {} bytes",
            mailbox::MAX_PAYLOAD_BYTES
        );

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting append_event transaction")?;

        let run_exists: bool = tx
            .query_row(
                "SELECT 1 FROM swarm_runs WHERE id = ?1",
                params![run_id],
                |_| Ok(true),
            )
            .optional()?
            .is_some();
        ensure!(run_exists, "run {run_id} does not exist");

        let seq: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM swarm_events WHERE run_id = ?1",
                params![run_id],
                |row| row.get(0),
            )
            .context("allocating event sequence")?;
        let event_id = Uuid::now_v7().to_string();
        tx.execute(
            "INSERT INTO swarm_events
             (id, run_id, seq, task_id, worker_id, attempt_id, actor_kind, actor_id,
              event_type, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                event_id,
                run_id,
                seq,
                task_id,
                worker_id,
                attempt_id,
                actor_kind,
                actor_id,
                event_type,
                encoded,
            ],
        )
        .context("inserting swarm event")?;
        tx.commit()?;

        Ok(SwarmEvent {
            id: event_id,
            run_id: run_id.to_string(),
            seq,
            task_id: task_id.to_string(),
            worker_id: worker_id.to_string(),
            attempt_id: attempt_id.to_string(),
            actor_kind: actor_kind.to_string(),
            actor_id: actor_id.to_string(),
            event_type: event_type.to_string(),
            payload_json: payload.clone(),
            created_at: "".to_string(),
        })
    }

    /// Lists events for a run with `seq > after_seq`, ordered by `seq`,
    /// bounded by `limit`.
    pub fn list_events(
        &self,
        run_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<SwarmEvent>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, run_id, seq, task_id, worker_id, attempt_id, actor_kind, actor_id,
                    event_type, payload_json, created_at
             FROM swarm_events
             WHERE run_id = ?1 AND seq > ?2
             ORDER BY seq
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![run_id, after_seq, limit as i64], |row| {
            Ok(SwarmEvent {
                id: row.get(0)?,
                run_id: row.get(1)?,
                seq: row.get(2)?,
                task_id: row.get(3)?,
                worker_id: row.get(4)?,
                attempt_id: row.get(5)?,
                actor_kind: row.get(6)?,
                actor_id: row.get(7)?,
                event_type: row.get(8)?,
                payload_json: serde_json::from_str(&row.get::<_, String>(9)?)
                    .context("decoding event payload")
                    .map_err(into_rusqlite)?,
                created_at: row.get(10)?,
            })
        })?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row.context("reading swarm event")?);
        }
        Ok(events)
    }

    /// Lists messages for a recipient in a run with `recipient_seq > after_seq`,
    /// ordered by `recipient_seq`, bounded by `limit`.
    pub fn list_messages(
        &self,
        run_id: &str,
        recipient_kind: &str,
        recipient_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<SwarmMessage>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, message_id, run_id, task_id, worker_id, attempt_id,
                    sender_kind, sender_id, recipient_kind, recipient_id,
                    correlation_id, kind, payload_json, recipient_seq,
                    delivery_state, created_at
             FROM swarm_messages
             WHERE run_id = ?1 AND recipient_kind = ?2 AND recipient_id = ?3
               AND recipient_seq > ?4
             ORDER BY recipient_seq
             LIMIT ?5",
        )?;
        let rows = stmt.query_map(
            params![run_id, recipient_kind, recipient_id, after_seq, limit as i64],
            |row| {
                Ok(SwarmMessage {
                    id: row.get(0)?,
                    message_id: row.get(1)?,
                    run_id: row.get(2)?,
                    task_id: row.get(3)?,
                    worker_id: row.get(4)?,
                    attempt_id: row.get(5)?,
                    sender_kind: row.get(6)?,
                    sender_id: row.get(7)?,
                    recipient_kind: row.get(8)?,
                    recipient_id: row.get(9)?,
                    correlation_id: row.get(10)?,
                    kind: row.get(11)?,
                    payload_json: serde_json::from_str(&row.get::<_, String>(12)?)
                        .context("decoding message payload")
                        .map_err(into_rusqlite)?,
                    recipient_seq: row.get(13)?,
                    delivery_state: row.get(14)?,
                    created_at: row.get(15)?,
                })
            },
        )?;
        let mut messages = Vec::new();
        for row in rows {
            messages.push(row.context("reading swarm message")?);
        }
        Ok(messages)
    }

    fn fetch_run(&self, run_id: &str) -> Result<Option<SwarmRun>> {
        self.conn
            .query_row(
                "SELECT id, owner_session_id, project_root, status, protocol_version,
                        created_at, updated_at
                 FROM swarm_runs WHERE id = ?1",
                params![run_id],
                |row| {
                    Ok(SwarmRun {
                        id: row.get(0)?,
                        owner_session_id: row.get(1)?,
                        project_root: row.get(2)?,
                        status: row.get(3)?,
                        protocol_version: row.get(4)?,
                        created_at: row.get(5)?,
                        updated_at: row.get(6)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }
}
