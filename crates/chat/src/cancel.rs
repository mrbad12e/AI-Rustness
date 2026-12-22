//! A cancellation token shared between a UI event loop and a running turn.
//!
//! It is only checked at tool boundaries, so a cancelled turn writes a normal
//! `[tool error: …]` result for the call it did not run and the transcript stays
//! replayable. A tool already in flight runs to completion.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A cancellation request shared between a UI event loop and a running turn.
///
/// The UI holds one copy and each nested turn (including a sub-agent's) observes it.
#[derive(Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    /// Requests cancellation; the running turn notices at its next tool
    /// boundary and stops instead of starting another tool call.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// Returns `true` once [`cancel`](Self::cancel) has been called.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Clears the request so a new turn starts fresh. The token outlives one
    /// turn: the UI resets it before each turn and cancels on Esc.
    pub fn reset(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
    }
}

impl std::fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}
