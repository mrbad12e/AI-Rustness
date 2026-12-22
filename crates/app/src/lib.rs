//! Shared application support for the interactive front ends.
//!
//! Both `repl` and `chat-tui` are thin front ends over the same binary-level
//! plumbing: provider credentials, model metadata, `@`-mention expansion, MCP
//! registry commands, prompt input, and curated memory. That plumbing used to
//! live in the binary crate next to the two front ends; keeping it here gives the
//! front ends a real dependency rather than reaching into `main`'s private
//! modules, and keeps `main` itself as only CLI wiring.

pub mod admin;
pub mod config;
pub mod cost;
pub mod cost_report;
pub mod doctor;
pub mod dream;
pub mod handoff;
pub mod mcp_cmd;
pub mod memorize;
pub mod memory;
pub mod mentions;
pub mod models;
pub mod project;
pub mod prompt;
pub mod schedule;
pub mod semantic;
pub mod transcript;
pub mod workers;

use store::Store;

/// The administrator-owned instructions file, injected into every session's
/// system prompt. `HARNESS_SYSTEM_INSTRUCTIONS` overrides it for an installer or
/// a test without touching `/etc`.
pub const SYSTEM_INSTRUCTIONS_FILE: &str = "/etc/my-harness/AGENTS.md";

/// The machine-wide instructions path, honoring `HARNESS_SYSTEM_INSTRUCTIONS`.
pub fn system_instructions_path() -> std::path::PathBuf {
    system_instructions_path_from(std::env::var_os("HARNESS_SYSTEM_INSTRUCTIONS"))
}

/// Resolve the instructions path from an explicit override, so tests need not
/// mutate the process environment.
fn system_instructions_path_from(override_path: Option<std::ffi::OsString>) -> std::path::PathBuf {
    match override_path {
        Some(path) if !path.to_string_lossy().trim().is_empty() => std::path::PathBuf::from(path),
        _ => std::path::PathBuf::from(SYSTEM_INSTRUCTIONS_FILE),
    }
}

/// Read machine-wide instructions from the configured path. A missing, unreadable
/// or invalid-UTF-8 file means "no machine-wide instructions" rather than failing
/// the session.
pub fn read_system_instructions() -> String {
    read_system_instructions_from(&system_instructions_path())
}

/// Read machine-wide instructions from an explicit path, so tests do not touch
/// the host's `/etc`.
pub fn read_system_instructions_from(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Build the generated parts of the system prompt for this run: the launch
/// directory the tools resolve against, machine-wide instructions, the memory
/// that applies to it, and the project's `HANDOFF.md` if an earlier session left
/// one.
///
/// Memory is re-read from `<launch>/.agents/memory/` and `~/.agents/memory/` each
/// time a history is built, so `memory_add` during a session is visible to the next
/// one without a restart, an edit made in an editor is picked up by the next turn,
/// and a `--resume` elsewhere picks up that project's entries. A directory that
/// cannot be read degrades to "no memory" rather than failing the session: recall
/// is an enhancement, not a prerequisite. The handoff is read the same way for the
/// same reason — `/clear` writes the file and starts a new session, so the file is
/// the only channel through which continuity survives the reset. Machine-wide
/// instructions are read from `/etc/my-harness/AGENTS.md` (or
/// `HARNESS_SYSTEM_INSTRUCTIONS`) on every history build, including sub-agents
/// and unattended runs.
pub fn prompt_parts(_store: &Store) -> (String, String, String, String) {
    prompt_parts_for(_store, &chat::launch_dir())
}

/// [`prompt_parts`] with an explicit directory, so a test can point it at a temp
/// project instead of the real launch directory.
pub fn prompt_parts_for(_store: &Store, launch_dir: &str) -> (String, String, String, String) {
    prompt_parts_with_instructions_for(_store, launch_dir, &read_system_instructions())
}

/// [`prompt_parts_for`] with explicit machine-wide instructions, so tests can
/// exercise the wiring without reading the host's `/etc`.
fn prompt_parts_with_instructions_for(
    _store: &Store,
    launch_dir: &str,
    global_instructions: &str,
) -> (String, String, String, String) {
    let memory = store::MemoryStore::new(launch_dir);
    (
        launch_dir.to_string(),
        global_instructions.to_string(),
        store::render_memory_block(&memory.all()),
        handoff::read(launch_dir),
    )
}

/// UUIDv7's first 8 hex chars only cover ~65 seconds, so show enough of the
/// timestamp plus version/random bits to keep ids distinct in `--list`.
pub fn short_session_id(id: &str) -> &str {
    id.get(..16).unwrap_or(id)
}

/// Clips a display string to `max` characters, marking the cut.
pub fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

/// Records the model for the next new session without failing the current one.
pub fn remember_active(provider: &str, base_url: &str, model: &str) {
    let active = config::ActiveModel {
        provider: provider.to_string(),
        base_url: base_url.to_string(),
        model: model.to_string(),
    };
    if let Err(error) = config::save_active(&active) {
        eprintln!("warning: could not save ~/.agents/active.json: {}", error);
    }
}

#[cfg(test)]
#[path = "../test/active.rs"]
mod tests;

#[cfg(test)]
#[path = "../test/admin.rs"]
mod admin_tests;

#[cfg(test)]
#[path = "../test/mention_adapter.rs"]
mod mention_adapter_tests;

#[cfg(test)]
#[path = "../test/memory.rs"]
mod memory_tests;

#[cfg(test)]
#[path = "../test/knowledge/mod.rs"]
mod knowledge_tests;

#[cfg(test)]
#[path = "../test/migrate.rs"]
mod migrate_tests;

#[cfg(test)]
#[path = "../test/mcp_cmd/mod.rs"]
mod mcp_cmd_tests;

#[cfg(test)]
#[path = "../test/schedule.rs"]
mod schedule_tests;

#[cfg(test)]
#[path = "../test/transcript.rs"]
mod transcript_tests;

#[cfg(test)]
#[path = "../test/doctor.rs"]
mod doctor_tests;

// Both new modules keep their tests at the crate root rather than in their own
// file, because each test needs a `Store` and a temp directory and the two helpers
// would otherwise be duplicated.
#[cfg(test)]
#[path = "../test/cost_report.rs"]
mod cost_report_tests;

#[cfg(test)]
#[path = "../test/project_config.rs"]
mod project_tests;

#[cfg(test)]
#[path = "../test/config_dialect.rs"]
mod config_dialect_tests;
