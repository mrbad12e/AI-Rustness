//! A cancellation token shared between a UI event loop and a running turn.
//!
//! The turn checks it at **tool boundaries** — before each model request and
//! before each tool call — instead of being dropped mid-flight. That keeps the
//! store consistent: a cancelled turn writes a normal `[tool error: …]`
//! result for the call it did not run, so the transcript stays replayable and
//! the model can react if the session is resumed.
//!
//! `Arc<AtomicBool>`, cheap to clone, `Send + Sync`, no async runtime
//! dependency. It does not interrupt anything in flight: a tool that has
//! already started runs to completion (a `bash` command is already bounded by
//! its own timeout).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// A cancellation request shared between a UI event loop and a running turn.
///
/// Clone freely: the UI holds one copy and requests cancellation, while each
/// nested turn (including a sub-agent's) holds a copy and observes it.
#[derive(Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    /// Requests cancellation. The running turn notices at its next tool
    /// boundary and stops instead of starting another tool call.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// Returns `true` once [`cancel`] has been called.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Clears the cancellation request so a new turn starts fresh.
    ///
    /// A token is meant to outlive a single turn: the UI holds one copy for
    /// the whole app loop, `reset`s it before each turn, and requests
    /// cancellation on Esc.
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
