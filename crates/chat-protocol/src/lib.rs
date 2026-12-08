//! Wire-level chat types shared by the chat client, commands, and UI layers.
//!
//! This crate deliberately has no HTTP, async runtime, storage, or tool
//! dependencies, so consumers that only format history or persist options can
//! avoid compiling the whole chat client.

use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct ThinkingKwargs {
    pub thinking: bool,
}

/// The provider's own token counts for one request.
///
/// These are *reported* numbers, not the four-characters-per-token estimate in
/// `crates/context` that drives the context gauge. The two are deliberately
/// separate: the estimate has to work before a request is sent, and this is only
/// available after the provider answers, so using one for the other's job would
/// either under-count the window or invent a bill.
///
/// `total` is not stored as a field because providers disagree about whether it
/// includes reasoning tokens; it is summed from the parts instead, so a broken
/// total cannot make the arithmetic in `/cost` disagree with its own components.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    /// Tokens the provider charged for the request (the whole history sent).
    #[serde(default)]
    pub input: u64,
    /// Tokens it charged for the reply, reasoning included where the provider
    /// counts it (OpenAI-compatible APIs do).
    #[serde(default)]
    pub output: u64,
}

impl TokenUsage {
    pub fn new(input: u64, output: u64) -> Self {
        Self { input, output }
    }

    pub fn total(&self) -> u64 {
        self.input.saturating_add(self.output)
    }

    /// Whether the provider actually reported anything.
    ///
    /// A gateway that omits `usage` must not be recorded as a free request: an
    /// absent count and a count of zero mean different things to a cost report,
    /// so the caller skips the row rather than writing a zero.
    pub fn is_reported(&self) -> bool {
        self.input > 0 || self.output > 0
    }

    pub fn merge(&mut self, other: TokenUsage) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
    }
}

/// Running totals for one session (or for the whole database, when summed).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageTotals {
    /// How many requests reported usage. Distinct from "messages", because one
    /// turn is one or more requests (every tool round is another request), and
    /// the count is what a per-request average needs.
    pub requests: u64,
    pub input: u64,
    pub output: u64,
}

impl UsageTotals {
    pub fn total(&self) -> u64 {
        self.input.saturating_add(self.output)
    }

    pub fn add(&mut self, usage: TokenUsage) {
        self.requests = self.requests.saturating_add(1);
        self.input = self.input.saturating_add(usage.input);
        self.output = self.output.saturating_add(usage.output);
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct ChatMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub type_field: String,
    pub function: FunctionCall,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

/// How many times one model request is attempted before the turn gives up.
///
/// Five, not three. Measured on a free NIM tier, three attempts with a 250ms
/// base all landed inside 750ms, so a per-minute budget — which resets once per
/// 1.5s at 40 RPM — billed all three against the same window and every attempt
/// failed. The backoff in `chat::retry` spreads five attempts over ~15s, which
/// can cross a window boundary.
pub const DEFAULT_RETRY_ATTEMPTS: usize = 5;

/// More attempts than this is not a retry budget, it is a hung turn.
pub const MAX_RETRY_ATTEMPTS: usize = 10;

/// The longest single wait a provider's `Retry-After` may impose, in seconds.
///
/// A provider may ask for the rest of the minute; obeying that is the point of
/// the header. A provider that asks for an hour is asking to hang an interactive
/// turn, so the wait is clamped and the next attempt may fail — which is better
/// than a frozen UI and is what `TurnReport::failure` reports.
pub const DEFAULT_RETRY_MAX_WAIT_SECS: u64 = 15;

/// Even a deliberately widened budget cannot ask for a wait past this.
pub const MAX_RETRY_MAX_WAIT_SECS: u64 = 60;

/// How long one attempt may go without hearing from the provider, in seconds.
///
/// Ten minutes, because this bounds *silence*, not work: a non-streaming
/// completion legitimately thinks for minutes before the first byte, whereas a
/// streamed reply has already shown its first delta within seconds. The same value
/// bounds the gap between two SSE chunks for that reason — a stream that has gone
/// this long without a byte is dead, not thinking.
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 600;

/// A bound of zero is "no silence bound at all"; past this it is not a timeout.
pub const MAX_REQUEST_TIMEOUT_SECS: u64 = 3_600;

/// Raises the attempt budget for this process: `HARNESS_RETRY_ATTEMPTS=8`.
///
/// A knob rather than a session field because the right budget describes the
/// network and the account's quota — a free tier that resets per minute needs
/// more patience than a paid one — and neither is a property of the
/// conversation. It is also not persisted for the same reason: a resumed session
/// must pick up the budget of the binary actually running it.
pub const RETRY_ATTEMPTS_ENV: &str = "HARNESS_RETRY_ATTEMPTS";

/// Widens the honoured `Retry-After`, in seconds: `HARNESS_RETRY_MAX_WAIT_SECS=30`.
pub const RETRY_MAX_WAIT_ENV: &str = "HARNESS_RETRY_MAX_WAIT_SECS";

/// Bounds how long an attempt may go without hearing from the provider:
/// `HARNESS_REQUEST_TIMEOUT_SECS=120`. `0` disables the bound.
pub const REQUEST_TIMEOUT_ENV: &str = "HARNESS_REQUEST_TIMEOUT_SECS";

/// A positive integer from the environment, or `None`.
///
/// A blank, non-numeric, or zero value is ignored rather than treated as an
/// instruction: `0` attempts would mean "never send the request", which is never
/// what an operator means by setting this.
fn parse_positive<T: std::str::FromStr + PartialEq + Default>(value: &str) -> Option<T> {
    let parsed: T = value.trim().parse().ok()?;
    (parsed != T::default()).then_some(parsed)
}

/// Persisted per-session request options. Old rows default missing fields.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SessionOptions {
    #[serde(default = "default_thinking")]
    pub thinking: bool,
    #[serde(default)]
    pub stream: bool,
    #[serde(default = "default_tool_choice")]
    pub tool_choice: String,
    /// Attempts per model request. **Not persisted** (see `stream` above for
    /// what is): the retry budget describes the network the *running binary*
    /// sees, not a property of the conversation, and writing it into
    /// `options_json` would freeze a resumed session on the budget of whichever
    /// build last saved it — including the old, too-short one. A resumed session
    /// therefore gets the current default, not the session's own.
    ///
    /// `default = …` is load-bearing *with* `skip`: a skipped field otherwise
    /// deserializes to `usize::default()`, which is 0 attempts and therefore no
    /// retry at all — silently reintroducing the bug this budget exists for.
    #[serde(skip, default = "default_retry_attempts")]
    pub retry_attempts: usize,
    /// Longest `Retry-After` honoured, in seconds. Not persisted, same reason.
    #[serde(skip, default = "default_retry_max_wait_secs")]
    pub retry_max_wait_secs: u64,
    /// How long one attempt may go without hearing from the provider.
    ///
    /// Two places read it: the whole request must start answering within it, and
    /// a stream must produce its next chunk within it. Without a bound, a
    /// half-open connection — the case a `429`-heavy free tier hits most, because
    /// the gateway drops rather than answers — hangs the turn with no error to
    /// retry and no message for the user, which is worse than any status code.
    #[serde(skip, default = "default_request_timeout_secs")]
    pub request_timeout_secs: u64,
}

fn default_tool_choice() -> String {
    "auto".to_string()
}

fn default_retry_attempts() -> usize {
    DEFAULT_RETRY_ATTEMPTS
}

fn default_retry_max_wait_secs() -> u64 {
    DEFAULT_RETRY_MAX_WAIT_SECS
}

fn default_request_timeout_secs() -> u64 {
    DEFAULT_REQUEST_TIMEOUT_SECS
}

/// Extended thinking is the default mode; `--no-thinking` turns it off.
fn default_thinking() -> bool {
    true
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            thinking: default_thinking(),
            stream: true,
            tool_choice: default_tool_choice(),
            retry_attempts: DEFAULT_RETRY_ATTEMPTS,
            retry_max_wait_secs: DEFAULT_RETRY_MAX_WAIT_SECS,
            request_timeout_secs: DEFAULT_REQUEST_TIMEOUT_SECS,
        }
    }
}

impl SessionOptions {
    /// Parses stored options, falling back to defaults for old or malformed rows.
    pub fn from_json(json: &str) -> Self {
        serde_json::from_str(json).unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("session options are always serializable")
    }

    /// The attempt budget actually used, with out-of-range values pulled back.
    ///
    /// Zero would mean "never send the request", which is never what a caller
    /// means, and an unbounded value is a hung turn; both are clamped here so
    /// the retry loop can treat the number as trustworthy.
    pub fn effective_retry_attempts(&self) -> usize {
        self.retry_attempts.clamp(1, MAX_RETRY_ATTEMPTS)
    }

    /// The `Retry-After` clamp actually used, in seconds; `None` is "no clamp".
    ///
    /// The stored `0` is the only way to say "wait as long as the provider asks".
    /// That is a deliberate opt-in rather than a default: a `Retry-After: 3600`
    /// obeyed by default is an hour-long frozen turn, which is why the default
    /// clamps. A caller that sets it has asked for patience and gets it.
    pub fn effective_retry_max_wait_secs(&self) -> Option<u64> {
        match self.retry_max_wait_secs {
            0 => None,
            seconds => Some(seconds.clamp(1, MAX_RETRY_MAX_WAIT_SECS)),
        }
    }

    /// The silence bound actually used, in seconds; `None` is "no bound".
    pub fn effective_request_timeout_secs(&self) -> Option<u64> {
        match self.request_timeout_secs {
            0 => None,
            seconds => Some(seconds.clamp(1, MAX_REQUEST_TIMEOUT_SECS)),
        }
    }

    /// Applies `HARNESS_RETRY_ATTEMPTS` / `HARNESS_RETRY_MAX_WAIT_SECS` on top of
    /// the stored options.
    ///
    /// Called once where options are loaded for a session, so every path — the
    /// chat turn, compaction, and an agent's background completion — reads the
    /// same budget. Ignored values are left as they were, so a typo in an env
    /// var cannot silently disable retrying.
    pub fn with_retry_overrides_from_env(mut self) -> Self {
        if let Some(value) = std::env::var(RETRY_ATTEMPTS_ENV)
            .ok()
            .as_deref()
            .and_then(parse_positive::<usize>)
        {
            self.retry_attempts = value;
        }
        if let Some(value) = std::env::var(RETRY_MAX_WAIT_ENV)
            .ok()
            .as_deref()
            .and_then(parse_positive::<u64>)
        {
            self.retry_max_wait_secs = value;
        }
        if let Some(value) = std::env::var(REQUEST_TIMEOUT_ENV)
            .ok()
            .as_deref()
            .and_then(parse_positive::<u64>)
        {
            self.request_timeout_secs = value;
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_or_zero_env_value_is_not_an_instruction() {
        // `0` attempts would mean "never send the request".
        assert_eq!(parse_positive::<usize>("0"), None);
        assert_eq!(parse_positive::<usize>(""), None);
        assert_eq!(parse_positive::<usize>("  "), None);
        assert_eq!(parse_positive::<usize>("many"), None);
        assert_eq!(parse_positive::<usize>("8"), Some(8));
        assert_eq!(parse_positive::<u64>(" 30 "), Some(30));
    }
}

/// Receives human-visible output while a turn runs.
///
/// The REPL uses `PrintObserver` for plain stdout; the TUI forwards these
/// calls into its transcript instead. Methods are no-ops by default so a
/// caller only has to implement what it cares about.
pub trait ChatObserver: Send {
    /// A complete reasoning block (non-streaming responses).
    fn thinking(&mut self, _text: &str) {}
    /// Reasoning text received while a response streams.
    fn thinking_delta(&mut self, _text: &str) {}
    /// Ends the streamed reasoning block, if one was opened.
    fn thinking_end(&mut self) {}
    /// A complete assistant message (non-streaming responses).
    fn assistant(&mut self, _text: &str) {}
    /// Assistant text received while a response streams.
    fn assistant_delta(&mut self, _text: &str) {}
    /// Ends the streamed assistant block, if one was opened.
    fn assistant_end(&mut self) {}
    /// A tool request, emitted before the tool runs.
    fn tool_call(&mut self, _name: &str, _arguments: &str) {}
    fn tool_result(&mut self, _name: &str, _text: &str, _is_error: bool) {}
    fn error(&mut self, _text: &str) {}
    fn warning(&mut self, _text: &str) {}
    /// A neutral status note (e.g. the result of `/compact`).
    fn info(&mut self, _text: &str) {}

    /// A message the user typed while the model was already working. It was
    /// inserted into the running turn, so the UI can show it where the model
    /// actually read it instead of at the bottom of the transcript.
    fn steering(&mut self, _text: &str) {}

    /// Announces that the assistant/thinking streamed output that follows comes
    /// from the given attribution (for example `[subagent:explorer]`).
    ///
    /// Called once at the start of a streamed block, never once per delta, so
    /// the label cannot be mistaken for the parent session's own output and is
    /// not repeated before every token. Default does nothing, so existing
    /// implementors keep compiling unchanged.
    fn attribution(&mut self, _who: &str) {}

    /// Ends the attributed streamed block opened by [`ChatObserver::attribution`].
    ///
    /// Anything the observer reports after this belongs to the parent session
    /// again. Default does nothing, so existing implementors keep compiling.
    fn attribution_end(&mut self) {}

    /// Notifies the observer that a sub-agent run has started.
    ///
    /// The observer owns exactly one [`SubagentInfo`] per run — that is what
    /// makes it *child-scoped*: every event and finish that follows belongs to
    /// this child until [`ChatObserver::subagent_finished` closes it out.
    fn subagent_started(&mut self, _child: &SubagentInfo) {}

    /// A single structured event from a running child, mirroring what the
    /// parent's observer would otherwise only see as labelled text.
    fn subagent_event(&mut self, _event: &SubagentEvent) {}

    /// Notifies the observer that the child run has ended, exactly once.
    ///
    /// This is the only "done" signal: it carries the run's step count and the
    /// reason it stopped early, so a UI that tracks the child closes the row
    /// here rather than reconstructing the end from a stream of events.
    fn subagent_finished(&mut self, _child: &SubagentInfo, _steps: usize, _stopped: Option<&str>) {}
}

/// Identity of one delegated child session.
///
/// An observer owns exactly one of these per run, which is what makes it
/// child-scoped: a child-scoped observer never mixes events from two different
/// delegations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentInfo {
    pub id: String,
    pub agent: String,
    pub provider: String,
    pub model: String,
    pub task: String,
}

/// A structured event from a running sub-agent, for the observer channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubagentEvent {
    ToolCall { tool: String, detail: String },
    Message { text: String },
    Warning { text: String },
}
