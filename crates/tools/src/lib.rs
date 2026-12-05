//! Sandboxed file and command tools exposed to the model.

pub mod sandbox;

use crate::sandbox::{run_command, SandboxedCommand};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io;
use std::io::Read;
use std::path::Path;
use std::process::Output;
use std::sync::OnceLock;
use todo::{todo_api, TodoApi, TodoFilter};

mod dispatch;
mod file;
mod knowledge;
mod memory;
mod search;
mod spec;
mod todos;
mod web;

pub(crate) use file::*;
pub(crate) use knowledge::*;
pub(crate) use memory::*;
pub(crate) use search::*;
pub(crate) use spec::*;
pub(crate) use todos::*;
pub(crate) use web::*;

pub use dispatch::execute_tool;

#[cfg(test)]
pub(crate) use dispatch::clip_tool_output;
pub use knowledge::{set_knowledge_db, with_note_scope};
pub use memory::set_memory_roots;
pub use spec::{
	subagent_tools, subagent_tools_scoped, tools, SubagentScope, ToolSpec, SUBAGENT_EXCLUDED_TOOLS,
};

#[cfg(test)]
#[path = "../test/tools.rs"]
mod tests;