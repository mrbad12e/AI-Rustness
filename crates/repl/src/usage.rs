//! Recording what a one-shot request cost.
//!
//! The chat turn records its own usage, because it is the only place that sees
//! every request of a turn and it already holds the `Store`. The one-shot paths —
//! `/dream`, `/memorize`, compaction, a scheduled job — are separate functions
//! that return their counts to the caller, so the caller has to write the row.
//! Doing that five times by hand is how four of them end up forgetting, so it
//! happens here once.

use chat::ChatObserver;
use store::{RequestKind, Session, Store};

/// Writes one one-shot request's usage, or explains why it could not.
///
/// Nothing is recorded for a provider that reported nothing: an absent `usage`
/// object is not a free request, and a zero row would count the request in
/// `/cost` while adding nothing to the total.
///
/// A failure to record is a warning, never an error. The request already
/// succeeded and its result is about to be used; losing the accounting must not
/// turn a successful `/dream` into a failed one.
pub fn record_usage(
    store: &Store,
    session: &Session,
    kind: RequestKind,
    usage: Option<chat::TokenUsage>,
    observer: &mut dyn ChatObserver,
) {
    let Some(usage) = usage.filter(|usage| usage.is_reported()) else {
        return;
    };
    if let Err(error) =
        store.record_usage(&session.id, kind, &session.model, usage.input, usage.output)
    {
        observer.warning(&format!("could not record token usage: {error:#}"));
    }
}
