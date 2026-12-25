use serde_json::Value;

use crate::background::with_background_owner;
use crate::decisions::with_decision_owner;
use crate::dispatch::execute_tool;
use crate::knowledge::with_note_scope;
use crate::sandbox::{GrantSnapshot, with_grant_scope};
use crate::swarm::{SwarmSession, with_swarm_scope};
use crate::todos::with_todo_owner;

/// Explicit inputs for one tool call: the grants and the identity it runs under.
///
/// Built by the caller for one turn from that turn's own session. `None` (or an
/// empty grant list) means the call has no such identity; it never falls back to
/// another turn's process-wide grants or owner.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolContext {
    /// Directory grants in force for the call, plus the subset that outlives the turn.
    pub grants: GrantSnapshot,
    /// Session id that owns background jobs, TODOs and pending decisions.
    pub owner: Option<String>,
    /// Display label for the owner (`leader`, the agent name). Never used for matching.
    pub label: Option<String>,
    /// Root session id that scopes shared notes. Not the job owner.
    pub note_run: Option<String>,
    /// Session that resolves swarm run-channel calls.
    pub swarm: Option<SwarmSession>,
}

impl ToolContext {
    /// A context with the given grants and no identity scopes.
    pub fn new(grants: GrantSnapshot) -> Self {
        Self {
            grants,
            ..Self::default()
        }
    }
}

/// Runs one synchronous tool call with an explicit context.
///
/// Installs the context's grants and identity for the duration of
/// [`execute_tool`](crate::execute_tool), then restores the previous values on
/// return, including on unwind. Empty values stay empty: an empty grant list does
/// not fall back to the process-wide grant registry, and `None` identity does not
/// inherit a value from an enclosing call.
///
/// The context is a thread-local scope. It does not cross an `.await`, and spawned
/// work does not inherit it: call `execute_tool_in` on the worker thread (for
/// example inside `spawn_blocking`) so that thread installs the same context.
pub fn execute_tool_in(name: &str, args: &Value, context: &ToolContext) -> Result<String, String> {
    with_grant_scope(&context.grants, || {
        with_background_owner(context.owner.as_deref(), || {
            with_decision_owner(context.owner.as_deref(), context.label.as_deref(), || {
                with_todo_owner(context.owner.as_deref(), context.label.as_deref(), || {
                    with_swarm_scope(context.swarm.as_ref(), || {
                        with_note_scope(context.note_run.as_deref(), || {
                            execute_tool(name, args)
                        })
                    })
                })
            })
        })
    })
}
