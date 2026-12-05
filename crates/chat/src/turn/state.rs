use super::*;

/// Synthetic permission target for the model's `todo_*` tools.
pub(crate) const TODO_TARGET: &str = "todo:todos";

/// The tool the model uses to ask for a directory the sandbox does not expose.
pub(crate) const REQUEST_ACCESS_TOOL: &str = "request_access";

/// The tool that delegates work to a sub-agent.
pub(crate) const SUBAGENT_TOOL: &str = "subagent";

/// Every MCP tool's local alias starts with this. Built-ins are all bare
/// `snake_case`, so the prefix collides with nothing, and it is what the turn
/// loop tests to route a call to the MCP hub instead of `execute_tool`.
pub(crate) const MCP_TOOL_PREFIX: &str = "mcp__";

/// How long a turn waits for a human `ask` answer. `poll` is answered by the
/// UI's event loop. A person deciding needs minutes, so the cap is generous;
/// but it is a *backstop* for an unanswered prompt (user walked away, terminal
/// detached, or no panel was ever raised), so the wait is announced first and
/// never runs forever.
pub(super) const APPROVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Steering messages typed while a turn is already running.
///
/// The UI owns the text; this handle is the shared mailbox between the event
/// loop (which fills it) and the turn (which drains it at tool boundaries). It
/// is cheap to clone, so the UI can hold a copy while the turn owns another.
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
/// A sub-agent run borrows the parent's approver, and the borrow has to outlive
/// the (boxed) nested future. Naming the shape here keeps `run_turn_with`
/// monomorphic instead of generic over the approver, which would make the
/// recursion in [`run_turn_with`] infinitely sized.
pub type ApprovalFlow<'a> = &'a mut (dyn Approver + 'a);

