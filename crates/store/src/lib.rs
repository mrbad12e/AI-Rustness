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
//! - `dream`: the offline curation pass that promotes notes into memory.
//! - `sessions`: session rows, lookup by id/prefix/`latest`, options, rename/delete.
//! - `messages`: message rows, title derivation, interrupted-tool repair.
//! - `memory`: curated, prompt-injected knowledge, stored as JSON files under
//!   `<project>/.agents/memory/` and `$HOME/.agents/memory/` (not in SQLite).
//! - `notes`: uncurated, append-only notes (the inbox memory is promoted from).
//! - `recall`: full-text search over the stored transcript.
//! - `embeddings`: the optional vector index beside the three text layers.
//! - `vector`: encode/decode and cosine similarity, with no dependency.
//! - `schedule`: scheduled jobs and their run log.
//! - `usage`: provider-reported token counts, one row per request.
//! - `admin`: the audit trail of administrative requests (grants nothing).
//! - `migrate`: append-only schema versions.

mod admin;
mod assets;
mod connection;
mod dream;
mod embeddings;
mod memory;
mod messages;
mod migrate;
mod notes;
mod recall;
mod schedule;
mod sessions;
mod swarm;
mod swarm_decision;
mod swarm_work;
mod usage;
pub mod vector;

pub use admin::{ADMIN_HISTORY_LIMIT, AdminRecord};
pub use assets::{AssetRef, StoredAsset, asset_path, content_id};
pub use connection::Store;
pub use dream::{
    Applied, Candidate, DREAM_SYSTEM_PROMPT, MAX_CANDIDATES, SETTLE_HOURS, Verdict, apply,
    build_prompt, parse_json_verdicts, parse_verdicts, select_candidates, settle_cutoff,
    verdict_format,
};
pub use embeddings::{
    EmbeddingKind, EmbeddingRow, EmbeddingSource, EmbeddingTarget, IndexCandidate, StoredEmbedding,
    VectorHit,
};
pub use memory::{
    EntryEdit, MEMORY_DIR, MEMORY_INJECT_MAX_CHARS, MEMORY_SUMMARY_CHARS, MEMORY_TRASH_DIR, Memory,
    MemoryFile, MemoryHit, MemoryStore, index_chars, memory_dir, render_memory_block, short_id,
    system_memory_dir,
};
pub use messages::{NewMessage, RewindPoint, StoredMessage};
pub use migrate::LATEST_SCHEMA_VERSION;
pub use notes::{NOTE_MAX_CHARS, Note, NoteHit};
pub use recall::RecallHit;
pub use schedule::{Kind, Mode, NewSchedule, Run, Schedule, validate_rules};
pub use sessions::{LoadedSession, NewSession, Session, SessionSummary};
pub use swarm::{SqliteMailbox, SwarmEvent, SwarmMessage, SwarmRun, SwarmStatus};
pub use swarm_decision::{SwarmDecision, SwarmEvidence};
pub use swarm_work::{
    AttemptStatus, NewSwarmTask, SwarmAttempt, SwarmTask, SwarmWorker, TaskStatus, WorkerStatus,
};
pub use usage::{RequestKind, UsageEvent, UsageReport};

#[cfg(test)]
#[path = "../test/memory/mod.rs"]
mod memory_tests;
#[cfg(test)]
#[path = "../test/store/mod.rs"]
mod tests;

#[cfg(test)]
#[path = "../test/notes.rs"]
mod notes_tests;

#[cfg(test)]
#[path = "../test/dream/mod.rs"]
mod dream_tests;

#[cfg(test)]
#[path = "../test/schedule.rs"]
mod schedule_tests;

#[cfg(test)]
#[path = "../test/swarm.rs"]
mod swarm_tests;

#[cfg(test)]
#[path = "../test/embeddings/mod.rs"]
mod embeddings_tests;

#[cfg(test)]
#[path = "../test/vector.rs"]
mod vector_tests;
