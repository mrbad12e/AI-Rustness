use super::*;

/// Synthetic permission target for the model's `todo_*` tools.
pub(crate) const TODO_TARGET: &str = "todo:todos";

/// The tool that delegates work to a sub-agent.
pub(crate) const SUBAGENT_TOOL: &str = "subagent";

/// Every MCP tool's local alias starts with this; it is how the turn loop routes
/// a call to the MCP hub instead of `execute_tool`.
pub(crate) const MCP_TOOL_PREFIX: &str = "mcp__";

/// How long a turn waits for a human `ask` answer: a backstop for a prompt nobody
/// answers (user walked away, terminal detached), announced before it waits.
pub(super) const APPROVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Steering messages typed while a turn is already running.
///
/// Shared mailbox between the UI's event loop (which fills it) and the turn
/// (which drains it at tool boundaries).
#[derive(Clone, Default)]
pub struct Steering {
    pending: Arc<Mutex<Vec<String>>>,
}

impl Steering {
    /// Queues a message for the running turn. Returns `false` when the text is
    /// empty after trimming.
    pub fn push(&self, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        // A poisoned lock only means another thread panicked mid-push; the
        // queue is still usable, so recover rather than dropping the message.
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(text.to_string());
        true
    }

    /// Removes and returns every queued message.
    pub fn drain(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    /// Whether the user has queued anything the turn has not read yet.
    pub fn is_empty(&self) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }
}

/// How a run of the tool loop answers an `ask` verdict.
///
/// Naming the shape keeps `run_turn_with` monomorphic; a generic approver would
/// make the nested future (and the recursion) infinitely sized.
pub type ApprovalFlow<'a> = &'a mut (dyn Approver + 'a);
