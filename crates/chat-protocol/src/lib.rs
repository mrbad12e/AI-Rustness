//! Wire-level chat types shared by the chat client, commands, and UI layers.
//!
//! No HTTP, async runtime, storage, or tool dependencies, so a consumer that only
//! formats history or persists options never compiles the chat client.
//!
//! [`Dialect`] lives here rather than in `chat` for the same reason: the session
//! row stores it, `store` is not allowed to depend on the chat client, and every
//! layer above the wire has to be able to name it.

mod dialect;
mod format;
mod message;
mod observer;
mod options;
mod usage;

pub use dialect::Dialect;
pub use format::ResponseFormat;
pub use message::{
    ChatMessage, ContentPart, FunctionCall, ImageUrl, Role, ThinkingKwargs, ToolCall,
};

#[cfg(test)]
#[path = "../test/options.rs"]
mod option_tests;

#[cfg(test)]
#[path = "../test/wire.rs"]
mod wire_tests;
pub use observer::{ChatObserver, SubagentEvent, SubagentInfo};
pub use options::{
    DEFAULT_REQUEST_TIMEOUT_SECS, DEFAULT_RETRY_ATTEMPTS, DEFAULT_RETRY_MAX_WAIT_SECS,
    DEFAULT_TOOL_CHOICE, EffortSupport, MAX_REQUEST_TIMEOUT_SECS, MAX_RETRY_ATTEMPTS,
    MAX_RETRY_MAX_WAIT_SECS, REQUEST_TIMEOUT_ENV, RETRY_ATTEMPTS_ENV, RETRY_MAX_WAIT_ENV,
    ReasoningAdapter, RetryKnob, SessionOptions, ThinkingEffort,
};
pub use usage::{TokenUsage, UsageTotals};

/// A positive integer from the environment, or `None`.
///
/// A blank, non-numeric, or zero value is ignored rather than obeyed: `0`
/// attempts would mean "never send the request", which no operator means by
/// setting it.
pub(crate) fn parse_positive<T: std::str::FromStr + PartialEq + Default>(value: &str) -> Option<T> {
    let parsed: T = value.trim().parse().ok()?;
    (parsed != T::default()).then_some(parsed)
}
