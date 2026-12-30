use serde_json::Value;
use std::cell::RefCell;
use std::sync::Arc;

use crate::background::with_background_owner;
use crate::decisions::with_decision_owner;
use crate::dispatch::execute_tool;
use crate::knowledge::with_note_scope;
use crate::sandbox::{GrantSnapshot, with_grant_scope};
use crate::todos::with_todo_owner;

pub type ToolCancel = Arc<dyn Fn() -> bool + Send + Sync>;

thread_local! {
    static TOOL_CANCEL: RefCell<Option<ToolCancel>> = const { RefCell::new(None) };
}

pub(crate) fn cancellation_requested() -> bool {
    TOOL_CANCEL.with(|cell| cell.borrow().as_ref().is_some_and(|cancel| cancel()))
}

fn with_cancellation<R>(cancel: Option<ToolCancel>, body: impl FnOnce() -> R) -> R {
    let previous = TOOL_CANCEL.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), cancel));
    let result = body();
    TOOL_CANCEL.with(|cell| *cell.borrow_mut() = previous);
    result
}

/// Explicit inputs for one tool call: the grants and the identity it runs under.
///
/// Built by the caller for one turn from that turn's own session. `None` (or an
/// empty grant list) means the call has no such identity; it never falls back to
/// another turn's process-wide grants or owner.
#[derive(Clone, Default)]
pub struct ToolContext {
    /// Directory grants in force for the call, plus the subset that outlives the turn.
    pub grants: GrantSnapshot,
    /// Session id that owns background jobs, TODOs and pending decisions.
    pub owner: Option<String>,
    /// Display label for the owner (`leader`, the agent name). Never used for matching.
    pub label: Option<String>,
    /// Root session id that scopes shared notes. Not the job owner.
    pub note_run: Option<String>,
    /// Cancellation predicate for interruptible tools.
    pub cancel: Option<ToolCancel>,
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
                    with_note_scope(context.note_run.as_deref(), || {
                        with_cancellation(context.cancel.clone(), || execute_tool(name, args))
                    })
                })
            })
        })
    })
}
