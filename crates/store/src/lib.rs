//! SQLite persistence for chat sessions and their transcripts.
//!
//! This crate knows nothing about HTTP or the chat wire format; it only stores
//! opaque message rows plus the raw `tool_calls` JSON needed for replay.
//!
//! The transcript mirrors the chat API wire format: one row per message, with the
//! assistant's `tool_calls` kept as raw JSON so it can be replayed unchanged.
//!
//! Layout:
//! - `connection`: opens the database, sets pragmas, runs migrations.
//! - `sessions`: session rows, lookup by id/prefix/`latest`, options, rename/delete.
//! - `messages`: message rows, title derivation, interrupted-tool repair.
//! - `migrate`: append-only schema versions.

mod connection;
mod messages;
mod migrate;
mod sessions;

pub use connection::Store;
pub use messages::{NewMessage, RewindPoint, StoredMessage};
pub use sessions::{LoadedSession, NewSession, Session, SessionSummary};

#[cfg(test)]
#[path = "../test/store.rs"]
mod tests;