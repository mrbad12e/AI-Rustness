//! Sandboxed file and command tools exposed to the model.

pub mod sandbox;

use crate::sandbox::SandboxedCommand;
use decision::{DecisionApi, Waited, decision_api};
use serde::Serialize;
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::io::Read;
use std::path::Path;
use std::process::Output;
use std::sync::OnceLock;
use todo::{TodoApi, TodoFilter, todo_api};

mod admin;
mod agent_jobs;
mod background;
mod context;
mod decisions;
mod disabled;
mod dispatch;
mod file;
mod images;
mod knowledge;
mod memory;
mod search;
mod semantic;
mod spec;
mod swarm;
mod todos;
mod web;

pub(crate) use decisions::*;
pub(crate) use file::*;
pub(crate) use knowledge::*;
pub(crate) use memory::*;
pub(crate) use search::*;
pub(crate) use semantic::*;
pub(crate) use spec::*;
pub(crate) use swarm::{mailbox_recv, mailbox_send, spawn};
pub(crate) use todos::*;
pub(crate) use web::*;

pub use context::{ToolContext, execute_tool_in};
pub use dispatch::clip_tool_output;
pub use dispatch::execute_tool;
pub use sandbox::GrantSnapshot;
pub use dispatch::render_subagent_list;
pub use images::adapter::ImageAdapter;
pub use images::{
    ImageConfig, LoadedImage, MAX_IMAGE_BYTES, configure_images, image_config, load_image,
};
pub(crate) use images::{generate_image, read_image};
pub use knowledge::{set_knowledge_db, with_note_scope};
pub use spec::{WORKER_EXCLUDED_TOOLS, worker_tools};
pub use swarm::{SwarmSession, current_swarm_scope, with_swarm_scope};

pub fn empty_search(name: &str, body: &str) -> bool {
    match name {
        "recall" => {
            body.starts_with("No stored message matches '")
                || body.starts_with("No messages are indexed yet")
        }
        "note_search" => body.starts_with("No note matches '"),
        "memory_search" => body.starts_with("No memory matches '"),
        "semantic_search" => body.starts_with("No semantic match for '"),
        "grep" => body.starts_with("No matches found."),
        _ => false,
    }
}
pub use admin::{
    OsPlan, OsRun, PackageManager, admin_enabled, admin_result, admin_settings,
    detected_package_manager, os_plan, os_plan_for, privileged_plan, resolve_package_manager,
    run_os_plan, set_admin_settings,
};
pub use background::{
    BACKGROUND_TTL, BackgroundJobView, ESCALATE_AFTER, MAX_BACKGROUND_JOBS, clear_hand_off_request,
    clear_session as clear_background_session, escalation, hand_off_pending,
    list_jobs as list_background_jobs, request_hand_off, session_ids as background_session_ids,
    with_background_owner,
};
pub fn kill_background_job(id: &str) -> Result<String, String> {
    background::kill(id)
}
pub fn list_background_jobs_for(owner: &str) -> Vec<background::BackgroundJobView> {
    background::list_jobs_for(owner)
}
pub use background::set_job_listener as set_background_job_listener;
pub use agent_jobs::{
    AGENT_TERMINAL_TTL, AgentCancel, AgentOutcome, AgentOutcomeKind, AgentState,
    MAX_AGENT_JOBS_PER_OWNER, MAX_AGENT_JOBS_PROCESS, MAX_TERMINAL_AGENT_JOBS_PER_OWNER,
    agent_cancel_requested, complete_agent_job, mark_agent_started, release_agent_reservation,
    reserve_agent_job, update_agent_progress,
};
pub use decisions::with_decision_owner;
pub use disabled::{disabled_tools, is_tool_disabled, set_disabled_tools};
pub use memory::{set_memory_roots, set_system_memory_root};
pub use semantic::{SemanticConfig, configure_semantic, semantic_config};
pub use spec::{
    BACKGROUND_SUBAGENT_TOOLS, SUBAGENT_EXCLUDED_TOOLS, SubagentScope, ToolSpec,
    background_subagent_tools, background_subagent_tools_with, subagent_tools,
    subagent_tools_scoped, subagent_tools_with, tools,
};
pub use todos::with_todo_owner;

#[cfg(test)]
#[path = "../test/tools/mod.rs"]
mod tests;
