//! Internal ACP types, validation, and the mailbox trait.
//!
//! This crate owns the Agent Communication Protocol (ACP) domain: opaque UUIDv7
//! identifiers, actor/recipient identity, message envelopes, payload validation,
//! and the [`Mailbox`] trait. It knows nothing about SQLite, HTTP, providers, or
//! the terminal UI — a SQLite implementation lives in `crates/store`
//! (`SqliteMailbox`, behind `Arc<Mutex<Store>>` because `Store` is `Send +
//! !Sync`).
//!
//! # Dependency boundary
//!
//! `mailbox` depends only on `serde`, `serde_json`, `uuid`, and `anyhow`. It
//! must not depend on `store`, `tools`, or `chat`, to keep the dependency graph
//! acyclic (`mailbox` ← `store` ← `tools`).

#![forbid(unsafe_code)]

use std::fmt::{self, Display};
use std::str::FromStr;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Maximum encoded payload size for a single message (64 KB).
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

// --- ID newtypes ----------------------------------------------------------

macro_rules! id_newtype {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        #[doc = concat!("An opaque ", stringify!($name), " identifier (UUIDv7 text).")]
        pub struct $name(pub String);

        impl $name {
            /// Parses and validates an ID, rejecting the empty string.
            pub fn new(id: impl Into<String>) -> Result<Self> {
                let id = id.into();
                ensure!(
                    !id.is_empty(),
                    concat!(stringify!($name), " must not be empty")
                );
                Ok(Self(id))
            }

            /// Generates a fresh UUIDv7 identifier.
            pub fn new_v7() -> Result<Self> {
                Self::new(Uuid::now_v7().to_string())
            }

            /// Returns the identifier as a string slice.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.pad(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = anyhow::Error;

            fn from_str(s: &str) -> Result<Self> {
                Self::new(s)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }
    };
}

id_newtype!(RunId);
id_newtype!(TaskId);
id_newtype!(WorkerId);
id_newtype!(AttemptId);
id_newtype!(MessageId);
id_newtype!(CorrelationId);

// --- Actor / recipient -----------------------------------------------------

/// The kind of actor that originates an event or sends a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    User,
    Orchestrator,
    Worker,
    Coordinator,
    System,
}

impl Display for ActorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ActorKind::User => f.pad("user"),
            ActorKind::Orchestrator => f.pad("orchestrator"),
            ActorKind::Worker => f.pad("worker"),
            ActorKind::Coordinator => f.pad("coordinator"),
            ActorKind::System => f.pad("system"),
        }
    }
}

impl FromStr for ActorKind {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "user" => Ok(ActorKind::User),
            "orchestrator" => Ok(ActorKind::Orchestrator),
            "worker" => Ok(ActorKind::Worker),
            "coordinator" => Ok(ActorKind::Coordinator),
            "system" => Ok(ActorKind::System),
            _ => bail!(r#"invalid actor kind "{s}""#),
        }
    }
}

/// The kind of a mailbox recipient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecipientKind {
    Worker,
    Orchestrator,
    Coordinator,
    User,
}

impl Display for RecipientKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecipientKind::Worker => f.pad("worker"),
            RecipientKind::Orchestrator => f.pad("orchestrator"),
            RecipientKind::Coordinator => f.pad("coordinator"),
            RecipientKind::User => f.pad("user"),
        }
    }
}

impl FromStr for RecipientKind {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "worker" => Ok(RecipientKind::Worker),
            "orchestrator" => Ok(RecipientKind::Orchestrator),
            "coordinator" => Ok(RecipientKind::Coordinator),
            "user" => Ok(RecipientKind::User),
            _ => bail!(r#"invalid recipient kind "{s}""#),
        }
    }
}

/// An actor: its role plus an opaque, runtime-injected identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Actor {
    pub kind: ActorKind,
    pub id: String,
}

impl Actor {
    pub fn new(kind: ActorKind, id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        ensure!(!id.is_empty(), "actor id must not be empty");
        Ok(Self { kind, id })
    }
}

/// A mailbox recipient: its role plus an opaque identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Recipient {
    pub kind: RecipientKind,
    pub id: String,
}

impl Recipient {
    pub fn new(kind: RecipientKind, id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        ensure!(!id.is_empty(), "recipient id must not be empty");
        Ok(Self { kind, id })
    }
}

// --- Message kinds ----------------------------------------------------------

/// The kind of an ACP mailbox message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    TaskAssignment,
    Status,
    Message,
    Question,
    ArtifactProposal,
    Checkpoint,
    Result,
    CancelRequest,
    Receipt,
}

impl Display for MessageKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MessageKind::TaskAssignment => f.pad("task_assignment"),
            MessageKind::Status => f.pad("status"),
            MessageKind::Message => f.pad("message"),
            MessageKind::Question => f.pad("question"),
            MessageKind::ArtifactProposal => f.pad("artifact_proposal"),
            MessageKind::Checkpoint => f.pad("checkpoint"),
            MessageKind::Result => f.pad("result"),
            MessageKind::CancelRequest => f.pad("cancel_request"),
            MessageKind::Receipt => f.pad("receipt"),
        }
    }
}

impl FromStr for MessageKind {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "task_assignment" => Ok(MessageKind::TaskAssignment),
            "status" => Ok(MessageKind::Status),
            "message" => Ok(MessageKind::Message),
            "question" => Ok(MessageKind::Question),
            "artifact_proposal" => Ok(MessageKind::ArtifactProposal),
            "checkpoint" => Ok(MessageKind::Checkpoint),
            "result" => Ok(MessageKind::Result),
            "cancel_request" => Ok(MessageKind::CancelRequest),
            "receipt" => Ok(MessageKind::Receipt),
            _ => bail!(r#"invalid message kind "{s}""#),
        }
    }
}

/// The delivery state of a persisted mailbox message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Pending,
    Delivered,
    Acknowledged,
}

impl Display for DeliveryState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeliveryState::Pending => f.pad("pending"),
            DeliveryState::Delivered => f.pad("delivered"),
            DeliveryState::Acknowledged => f.pad("acknowledged"),
        }
    }
}

impl FromStr for DeliveryState {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "pending" => Ok(DeliveryState::Pending),
            "delivered" => Ok(DeliveryState::Delivered),
            "acknowledged" => Ok(DeliveryState::Acknowledged),
            _ => bail!(r#"invalid delivery state "{s}""#),
        }
    }
}

// --- Envelope / receipt / cursor -------------------------------------------

/// An outbound message submitted to the mailbox. The sender is injected by the
/// runtime at delivery time and is not part of the submission.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NewMessage {
    pub message_id: MessageId,
    pub run_id: RunId,
    pub task_id: Option<TaskId>,
    pub worker_id: Option<WorkerId>,
    pub attempt_id: Option<AttemptId>,
    pub kind: MessageKind,
    pub recipient: Recipient,
    pub correlation_id: Option<CorrelationId>,
    /// A JSON object. Capped at [`MAX_PAYLOAD_BYTES`] by [`validate_message`].
    pub payload: serde_json::Value,
}

/// A persisted mailbox message as returned by [`Mailbox::receive`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Envelope {
    pub message_id: MessageId,
    pub run_id: RunId,
    pub task_id: Option<TaskId>,
    pub worker_id: Option<WorkerId>,
    pub attempt_id: Option<AttemptId>,
    pub sender_kind: ActorKind,
    pub sender_id: String,
    pub recipient_kind: RecipientKind,
    pub recipient_id: String,
    pub correlation_id: Option<CorrelationId>,
    pub kind: MessageKind,
    pub payload: serde_json::Value,
    pub recipient_seq: i64,
    pub delivery_state: DeliveryState,
    pub created_at: String,
}

/// The outcome of [`Mailbox::send`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReceiptStatus {
    /// The message was inserted and a `message_accepted` event recorded.
    Accepted,
    /// A message with the same `(run_id, message_id)` already existed; no new
    /// recipient sequence was allocated and the original receipt is returned.
    Deduplicated,
    /// The message was rejected (unknown run, cross-run addressing, etc.).
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageReceipt {
    pub status: ReceiptStatus,
    pub message_id: MessageId,
    /// Allocated recipient sequence; `None` when the message was deduplicated.
    pub recipient_seq: Option<i64>,
}

/// A durable cursor: the highest acknowledged `recipient_seq` for a recipient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Cursor(pub i64);

impl Cursor {
    pub fn new(seq: i64) -> Self {
        Self(seq)
    }

    /// A cursor positioned before the first message.
    pub fn before_first() -> Self {
        Self(0)
    }

    pub fn seq(self) -> i64 {
        self.0
    }
}

impl Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for Cursor {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let seq: i64 = s.parse().context("cursor must be an integer")?;
        Ok(Self(seq))
    }
}

// --- Validation -------------------------------------------------------------

/// Validates a `NewMessage` before it is sent: the payload must be a JSON
/// object within the encoded size cap. IDs are non-empty by construction of
/// their newtypes.
pub fn validate_message(message: &NewMessage) -> Result<()> {
    ensure!(
        message.payload.is_object(),
        "message payload must be a JSON object"
    );
    let encoded = serde_json::to_string(&message.payload)
        .context("serializing message payload")?;
    ensure!(
        encoded.len() <= MAX_PAYLOAD_BYTES,
        "message payload exceeds {MAX_PAYLOAD_BYTES} bytes"
    );
    Ok(())
}

// --- The mailbox trait ------------------------------------------------------

/// Durable at-least-once mailbox for ACP messages.
///
/// Implementations are expected to insert a message and its
/// `message_accepted` event atomically, allocate a monotonic recipient
/// sequence per `(run, recipient)`, and deduplicate on `(run_id, message_id)`.
pub trait Mailbox: Send + Sync {
    /// Submits a message from `actor`. Returns the delivery receipt.
    fn send(&self, actor: &Actor, message: NewMessage) -> Result<MessageReceipt>;

    /// Returns messages addressed to `recipient` with `recipient_seq > after`,
    /// ordered by `recipient_seq` ascending and bounded by `limit`.
    fn receive(
        &self,
        recipient: &Recipient,
        after: Cursor,
        limit: usize,
    ) -> Result<Vec<Envelope>>;

    /// Records that `recipient` has accepted every message up through
    /// `through`, advancing its durable cursor.
    fn acknowledge(&self, recipient: &Recipient, through: Cursor) -> Result<()>;
}

// --- Tests ------------------------------------------------------------------

#[cfg(test)]
#[path = "../test/mod.rs"]
mod tests;
