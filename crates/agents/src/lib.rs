//! Managed assistant agents: named personas with a system prompt, optional
//! preferred model/provider, and a description.
//!
//! Stored as one JSON file per agent under `~/.agents/agents/`. Beyond the local
//! filesystem this crate is transport- and storage-agnostic: it knows nothing about
//! HTTP, SQLite, or the TUI.

mod agent;
mod fallback;
mod store;

pub use agent::{Agent, AgentScope, validate_name};
pub use fallback::AgentFallback;
pub use store::{AgentStore, agent_dir};

#[cfg(test)]
#[path = "../test/agents.rs"]
mod tests;
