//! Swarm runtime persistence over SQLite: runs, events, mailbox messages,
//! and mailbox cursors.
//!
//! `swarm_runs.status` is a [`SwarmStatus`], not a string: §4 of
//! `docs/swarm-architecture.md` is a state machine, and a state the code cannot
//! name is one the coordinator would have to guess about. The column stays
//! `TEXT` with no `CHECK` — the only writers are `create_run` and
//! `set_run_status`, both of which take the enum, and enforcing it in SQLite
//! would mean rebuilding `swarm_runs` and every cascading child for a constraint
//! the API already holds.
//!
//! `swarm_messages.delivery_state` is **reserved, not live**: delivery is
//! cursor-based (a reader asks for `recipient_seq > cursor` and `acknowledge`
//! advances `swarm_mailbox_cursors`), so `send` leaves the column at its schema
//! default and nothing transitions it. A later transition pass can use it
//! without a migration.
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
pub struct SqliteMailbox {
    pub(crate) store: Arc<Mutex<Store>>,
    pub(crate) run_id: RunId,
}

impl SqliteMailbox {
    /// Binds a mailbox to one run. Two mailboxes for the same run must share one
    /// `Store` when they are used concurrently, which is why the constructor takes
    /// ownership and the type is cheap to `Clone`.
    pub fn new(store: Store, run_id: RunId) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            run_id,
        }
    }
}

impl SqliteMailbox {
    /// The durable read position of `recipient` in this run.
    pub fn cursor(&self, recipient: &Recipient) -> Result<i64> {
        let store = self
            .store
            .lock()
            .map_err(|e| anyhow::anyhow!("store lock poisoned: {e}"))?;
        store.mailbox_cursor(
            self.run_id.as_str(),
            &recipient.kind.to_string(),
            &recipient.id,
        )
    }

    /// Hands `recipient` everything it has not read yet and advances its durable
    /// cursor to the last message returned.
    ///
    /// This is the one pull a reader performs, and it is `receive` + `acknowledge`
    /// in one call for a reason: a tool call has no memory between invocations, so
    /// a reader that received without acknowledging would re-serve its whole mailbox
    /// on the next call, and one that acknowledged a guessed cursor would skip a
    /// report. Both halves want the same lock, so they belong together.
    ///
    /// `receive` is still the primitive: `Cursor` stays the caller's decision
    /// wherever a reader needs to re-read (a monitor resuming at a position).
    pub fn receive_next(
        &self,
        recipient: &Recipient,
        limit: usize,
    ) -> Result<(Vec<Envelope>, Cursor)> {
        let after = self.cursor(recipient)?;
        let envelopes = mailbox::Mailbox::receive(self, recipient, Cursor::new(after), limit)?;
        let through = envelopes
            .last()
            .map(|envelope| envelope.recipient_seq)
            .unwrap_or(after);
        if through > after {
            mailbox::Mailbox::acknowledge(self, recipient, Cursor::new(through))?;
        }
        Ok((envelopes, Cursor::new(through)))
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

        // `delivery_state` is deliberately absent from this column list: it is
        // reserved for a later transition pass, and cursor-based delivery is
        // what actually decides whether a message was seen.
        tx.execute(
            "INSERT INTO swarm_messages
             (message_id, run_id, task_id, worker_id, attempt_id,
              sender_kind, sender_id, recipient_kind, recipient_id,
              correlation_id, kind, payload_json, recipient_seq)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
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

/// Maps a `swarm_runs` row (in the column order every query in this module
/// selects) to a [`SwarmRun`].
///
/// Shared for the reason [`event_from_row`] is: `fetch_run`, `list_runs` and
/// `latest_run_for_session` must not disagree about what a row means, and the
/// status parse in particular is the one place a reader could diverge.
fn run_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SwarmRun> {
    Ok(SwarmRun {
        id: row.get(0)?,
        owner_session_id: row.get(1)?,
        project_root: row.get(2)?,
        status: row
            .get::<_, String>(3)?
            .parse::<SwarmStatus>()
            .map_err(into_rusqlite)?,
        protocol_version: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
        orchestrator_session_id: row.get(7)?,
    })
}

/// Maps a `swarm_events` row (in the column order every query in this module
/// selects) to a [`SwarmEvent`]. Shared so `append_event`'s read-back and
/// `list_events` cannot disagree about what a row means.
#[allow(dead_code)]
fn event_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SwarmEvent> {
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

/// The run state machine from `docs/swarm-architecture.md` §4.
///
/// The database stores the text form; every read parses it through this type, so
/// a row whose status this build does not know is an error rather than a run the
/// coordinator silently mis-drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwarmStatus {
    Created,
    Planning,
    Active,
    Sleeping,
    Blocked,
    Completed,
    Failed,
    Cancelling,
    Cancelled,
}

impl SwarmStatus {
    /// Every state, in the order §4 introduces them.
    pub const ALL: [Self; 9] = [
        Self::Created,
        Self::Planning,
        Self::Active,
        Self::Sleeping,
        Self::Blocked,
        Self::Completed,
        Self::Failed,
        Self::Cancelling,
        Self::Cancelled,
    ];

    /// The stored text form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Planning => "planning",
            Self::Active => "active",
            Self::Sleeping => "sleeping",
            Self::Blocked => "blocked",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelling => "cancelling",
            Self::Cancelled => "cancelled",
        }
    }

    /// `completed`, `failed` and `cancelled` end a run: a later user request
    /// opens a new run linked to this one instead of reopening its history.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    /// The transitions §4 permits.
    ///
    /// `created -> failed` and `planning -> failed | cancelling` are drawn there
    /// because a run whose plan cannot be produced has to be able to end: §15 q11
    /// records that the first version of this table omitted them, which left a
    /// coordinator with nothing to do but leak the row. They are the only edges
    /// added — a `created -> completed` shortcut would let a run claim work it
    /// never planned.
    pub fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Created => matches!(next, Self::Planning | Self::Failed),
            Self::Planning => matches!(next, Self::Active | Self::Failed | Self::Cancelling),
            Self::Active => matches!(
                next,
                Self::Sleeping | Self::Blocked | Self::Completed | Self::Failed | Self::Cancelling
            ),
            Self::Sleeping => {
                matches!(next, Self::Active | Self::Blocked | Self::Cancelling)
            }
            Self::Blocked => matches!(next, Self::Planning | Self::Active | Self::Cancelling),
            Self::Cancelling => matches!(next, Self::Cancelled | Self::Failed),
            Self::Completed | Self::Failed | Self::Cancelled => false,
        }
    }
}

impl std::str::FromStr for SwarmStatus {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Ok(match value {
            "created" => Self::Created,
            "planning" => Self::Planning,
            "active" => Self::Active,
            "sleeping" => Self::Sleeping,
            "blocked" => Self::Blocked,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelling" => Self::Cancelling,
            "cancelled" => Self::Cancelled,
            other => anyhow::bail!("unknown swarm run status {other:?}"),
        })
    }
}

impl std::fmt::Display for SwarmStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One persisted swarm run.
#[derive(Debug, Clone)]
pub struct SwarmRun {
    pub id: String,
    /// The human's session: what a report is asked for.
    pub owner_session_id: String,
    /// The session that speaks for this run (the orchestrator's). Empty for a row
    /// created before migration 018.
    pub orchestrator_session_id: String,
    pub project_root: String,
    pub status: SwarmStatus,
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
    ///
    /// The caller chooses the initial status — a coordinator-created run starts
    /// at [`SwarmStatus::Created`], while a run reconstructed from another
    /// machine may start further along. The state machine governs *transitions*
    /// (see [`Store::set_run_status`]), not the first row.
    pub fn create_run(
        &mut self,
        run_id: &str,
        owner_session_id: &str,
        orchestrator_session_id: &str,
        project_root: &str,
        status: SwarmStatus,
        protocol_version: i64,
    ) -> Result<SwarmRun> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO swarm_runs
             (id, owner_session_id, orchestrator_session_id, project_root, status,
              protocol_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                run_id,
                owner_session_id,
                orchestrator_session_id,
                project_root,
                status.as_str(),
                protocol_version
            ],
        )
        .with_context(|| format!("creating swarm run {run_id}"))?;
        tx.commit()?;
        self.fetch_run(run_id)?
            .ok_or_else(|| anyhow::anyhow!("run {run_id} disappeared after insert"))
    }

    /// Moves a run to `next`, refusing a transition §4 does not permit and
    /// bumping `updated_at` in the same statement.
    ///
    /// The current status is read inside the `BEGIN IMMEDIATE` transaction, so
    /// two coordinators racing the same run get one winner and one rejection
    /// rather than a lost check.
    pub fn set_run_status(&mut self, run_id: &str, next: SwarmStatus) -> Result<SwarmRun> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting set_run_status transaction")?;

        let stored: String = tx
            .query_row(
                "SELECT status FROM swarm_runs WHERE id = ?1",
                params![run_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("run {run_id} does not exist"))?;
        let current = stored
            .parse::<SwarmStatus>()
            .with_context(|| format!("run {run_id} carries an unreadable status"))?;
        ensure!(
            current.can_transition_to(next),
            "run {run_id} cannot move from {current} to {next}"
        );

        let changed = tx
            .execute(
                "UPDATE swarm_runs
                 SET status = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 WHERE id = ?1",
                params![run_id, next.as_str()],
            )
            .context("updating swarm run status")?;
        ensure!(changed == 1, "run {run_id} disappeared during the status update");
        tx.commit()?;

        self.fetch_run(run_id)?
            .ok_or_else(|| anyhow::anyhow!("run {run_id} disappeared after the status update"))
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

        // Read the row back so `created_at` is the database's value rather than
        // an invented `""`: the timestamp is written by the column default, and
        // an event whose time is empty is an event nothing can order or
        // correlate against a mailbox message.
        self.fetch_event(&event_id)?
            .ok_or_else(|| anyhow::anyhow!("event {event_id} disappeared after insert"))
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
        let rows = stmt.query_map(params![run_id, after_seq, limit as i64], event_from_row)?;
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

    /// A recipient's durable read cursor in this run: the highest
    /// `recipient_seq` it has acknowledged (`0` when it never has).
    ///
    /// `mailbox_recv` reads this, asks the mailbox for what is after it, and
    /// acknowledges up to the last message it handed back. The cursor lives here
    /// rather than in the tool because a tool call has no memory between calls, and
    /// a reader that guessed would either re-serve a report or skip one.
    pub fn mailbox_cursor(
        &self,
        run_id: &str,
        recipient_kind: &str,
        recipient_id: &str,
    ) -> Result<i64> {
        let cursor: Option<i64> = self
            .conn
            .query_row(
                "SELECT cursor_seq FROM swarm_mailbox_cursors
                 WHERE run_id = ?1 AND recipient_kind = ?2 AND recipient_id = ?3",
                params![run_id, recipient_kind, recipient_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(cursor.unwrap_or(0))
    }

    /// The run whose orchestrator is `session_id`, or `None`.
    ///
    /// This is the lookup that makes `spawn` and `mailbox_send` scoped without a
    /// run identifier anywhere in a prompt or a tool argument: the turn loop knows
    /// which session it is running, and the run row knows which session speaks for
    /// it. A session that speaks for no run gets `None`, so a tool reached from an
    /// ordinary session fails as "outside a run" rather than acting on a stale one.
    pub fn run_for_orchestrator(&self, session_id: &str) -> Result<Option<SwarmRun>> {
        let row = self
            .conn
            .query_row(
                "SELECT id, owner_session_id, project_root, status, protocol_version,
                        created_at, updated_at, orchestrator_session_id
                 FROM swarm_runs
                 WHERE orchestrator_session_id = ?1
                 ORDER BY created_at DESC, id DESC
                 LIMIT 1",
                params![session_id],
                run_from_row,
            )
            .optional()?;
        Ok(row)
    }

    /// Reads one run, or `None` when the id is unknown.
    ///
    /// A row whose status this build cannot parse is an **error**, not `None`:
    /// "this run is in a state I do not understand" and "there is no such run"
    /// are different answers, and a monitor that shows the second for the first
    /// is worse than one that shows a failure.
    pub fn get_run(&self, run_id: &str) -> Result<Option<SwarmRun>> {
        self.fetch_run(run_id)
    }

    /// Runs newest first, bounded by `limit`.
    ///
    /// The listing exists for the two readers that need one without an id: bare
    /// `/swarm` reporting the owning session's run, and (later) the monitor. It is
    /// deliberately a plain list rather than a filter language — a query surface
    /// that can express "every run with status X" is a control surface, and this
    /// version is read-only.
    pub fn list_swarm_runs(&self, limit: usize) -> Result<Vec<SwarmRun>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, owner_session_id, project_root, status, protocol_version,
                    created_at, updated_at, orchestrator_session_id
             FROM swarm_runs
             ORDER BY created_at DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], run_from_row)?;
        let mut runs = Vec::new();
        for row in rows {
            runs.push(row.context("reading swarm run")?);
        }
        Ok(runs)
    }

    /// The newest run owned by `owner_session_id`, or `None`.
    ///
    /// This is what a bare `/swarm` reports: a store read, so asking "what did my
    /// run do?" costs no coordinator work and no model call.
    pub fn latest_run_for_session(&self, owner_session_id: &str) -> Result<Option<SwarmRun>> {
        let row = self
            .conn
            .query_row(
                "SELECT id, owner_session_id, project_root, status, protocol_version,
                        created_at, updated_at, orchestrator_session_id
                 FROM swarm_runs
                 WHERE owner_session_id = ?1
                 ORDER BY created_at DESC, id DESC
                 LIMIT 1",
                params![owner_session_id],
                run_from_row,
            )
            .optional()?;
        Ok(row)
    }

    fn fetch_run(&self, run_id: &str) -> Result<Option<SwarmRun>> {
        self.conn
            .query_row(
                "SELECT id, owner_session_id, project_root, status, protocol_version,
                        created_at, updated_at, orchestrator_session_id
                 FROM swarm_runs WHERE id = ?1",
                params![run_id],
                run_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    fn fetch_event(&self, event_id: &str) -> Result<Option<SwarmEvent>> {
        self.conn
            .query_row(
                "SELECT id, run_id, seq, task_id, worker_id, attempt_id, actor_kind, actor_id,
                        event_type, payload_json, created_at
                 FROM swarm_events WHERE id = ?1",
                params![event_id],
                event_from_row,
            )
            .optional()
            .map_err(Into::into)
    }
}
