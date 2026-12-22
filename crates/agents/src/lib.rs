//! Managed assistant agents: named personas with a system prompt, optional
//! preferred model/provider, and a description.
//!
//! Agents are stored as individual JSON files under `~/.agents/agents/`, one
//! file per agent. This crate is deliberately transport- and storage-agnostic
//! beyond the local filesystem: it knows nothing about HTTP, SQLite, or the
//! TUI.

mod agent;
mod store;

pub use agent::{Agent, AgentScope, validate_name};
pub use store::{AgentStore, agent_dir};

#[cfg(test)]
#[path = "../test/agents.rs"]
mod tests;
