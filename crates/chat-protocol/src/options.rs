//! Per-session request options: what is persisted, and what only the running
//! binary may decide.

use serde::{Deserialize, Serialize};

use crate::parse_positive;

/// "auto" is the only tool choice this harness uses.
pub const DEFAULT_TOOL_CHOICE: &str = "auto";

/// How many times one model request is attempted before the turn gives up.
///
/// Five, not three: measured on a free NIM tier, three attempts on a 250 ms base
/// all landed inside 750 ms, so a per-minute budget — which resets once per 1.5 s
/// at 40 RPM — billed all three against the same window and every attempt failed.
/// The backoff in `chat::retry` spreads five attempts over ~15 s, which can cross
/// a window boundary.
pub const DEFAULT_RETRY_ATTEMPTS: usize = 5;

/// More attempts than this is not a retry budget, it is a hung turn.
pub const MAX_RETRY_ATTEMPTS: usize = 10;

/// The longest single wait a provider's `Retry-After` may impose, in seconds.
///
/// A provider may ask for the rest of the minute, and obeying that is the point
/// of the header; one that asks for an hour is asking to hang an interactive
/// turn. The wait is clamped and the next attempt may fail, which beats a frozen
/// UI and is what `TurnReport::failure` reports.
pub const DEFAULT_RETRY_MAX_WAIT_SECS: u64 = 15;

/// Even a deliberately widened budget cannot ask for a wait past this.
pub const MAX_RETRY_MAX_WAIT_SECS: u64 = 60;

/// How long one attempt may go without hearing from the provider, in seconds.
///
/// Ten minutes, because this bounds *silence*, not work: a non-streaming
/// completion legitimately thinks for minutes before the first byte, while a
/// streamed reply has shown its first delta within seconds. The same value
/// bounds the gap between two SSE chunks — a stream this long without a byte is
/// dead, not thinking.
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 600;

/// A bound of zero is "no silence bound at all"; past this it is not a timeout.
pub const MAX_REQUEST_TIMEOUT_SECS: u64 = 3_600;

/// Persisted per-session request options. Old rows default missing fields.
///
/// The retry budget and the timeout are deliberately **not persisted**: they
/// describe the network the *running binary* sees, not the conversation, so
/// writing them into `options_json` would freeze a resumed session on the budget
/// of whichever build last saved it — including the old, too-short one. A resumed
/// session therefore gets the current default.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SessionOptions {
    /// Extended thinking is the default mode; `--no-thinking` turns it off.
    #[serde(default = "default_thinking")]
    pub thinking: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ThinkingEffort>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default = "default_tool_choice")]
    pub tool_choice: String,
    /// `default = …` is load-bearing *with* `skip`: a skipped field otherwise
    /// deserializes to `usize::default()`, which is 0 attempts and therefore no
    /// retry at all — silently reintroducing the bug the budget exists for.
    #[serde(skip, default = "default_retry_attempts")]
    pub retry_attempts: usize,
    #[serde(skip, default = "default_retry_max_wait_secs")]
    pub retry_max_wait_secs: u64,
    #[serde(skip, default = "default_request_timeout_secs")]
    pub request_timeout_secs: u64,
    /// An output ceiling for this session's requests, when one is needed.
    ///
    /// Not persisted for the same reason as the retry knobs: it describes one run's
    /// budget, not the conversation. A swarm attempt sets it so a looping worker
    /// stops at a number the coordinator can see, instead of a provider's own
    /// ceiling four minutes later; every ordinary session leaves it `None`.
    #[serde(skip, default)]
    pub max_output_tokens: Option<u32>,
}

fn default_thinking() -> bool {
    true
}

fn default_tool_choice() -> String {
    DEFAULT_TOOL_CHOICE.to_string()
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

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            thinking: default_thinking(),
            effort: None,
            stream: true,
            tool_choice: default_tool_choice(),
            retry_attempts: default_retry_attempts(),
            retry_max_wait_secs: default_retry_max_wait_secs(),
            request_timeout_secs: default_request_timeout_secs(),
            max_output_tokens: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingEffort {
    Low,
    Medium,
    High,
}

impl ThinkingEffort {
    pub fn budget(self) -> u64 {
        match self {
            Self::Low => 1024,
            Self::Medium => 8192,
            Self::High => 16384,
        }
    }
}

impl SessionOptions {
    pub fn set_effort(&mut self, value: &str) -> Result<(), String> {
        self.effort = match value {
            "low" => Some(ThinkingEffort::Low),
            "medium" => Some(ThinkingEffort::Medium),
            "high" => Some(ThinkingEffort::High),
            "default" | "off" => None,
            _ => return Err("effort must be low, medium, high, default or off".into()),
        };
        self.thinking = value != "off";
        Ok(())
    }

    /// Parses stored options, falling back to defaults for old or malformed rows.
    pub fn from_json(json: &str) -> Self {
        serde_json::from_str(json).unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("session options are always serializable")
    }

    /// The attempt budget actually used, with out-of-range values pulled back.
    ///
    /// Zero would mean "never send the request" and an unbounded value is a hung
    /// turn, so the retry loop can treat the number as trustworthy.
    pub fn effective_retry_attempts(&self) -> usize {
        self.retry_attempts.clamp(1, MAX_RETRY_ATTEMPTS)
    }

    /// The `Retry-After` clamp actually used, in seconds; `None` is "no clamp".
    ///
    /// The stored `0` is the only way to say "wait as long as the provider
    /// asks". That is an opt-in rather than a default, because a
    /// `Retry-After: 3600` obeyed by default is an hour-long frozen turn; a
    /// caller that sets it has asked for patience and gets it.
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

    /// Applies the `HARNESS_*` overrides on top of the stored options.
    ///
    /// Called once where options are loaded for a session, so every path — the
    /// chat turn, compaction, and an agent's background completion — reads the
    /// same budget. An ignored value is left as it was, so a typo in an env var
    /// cannot silently disable retrying.
    pub fn with_retry_overrides_from_env(mut self) -> Self {
        for knob in RetryKnob::ALL {
            if let Some(value) = knob.read_from_env() {
                knob.assign(&mut self, value);
            }
        }
        self
    }
}

/// One runtime override: the env var that carries it, and the field it writes.
///
/// A knob rather than a session field because the right budget describes the
/// network and the account's quota — a free tier that resets per minute needs more
/// patience than a paid one — and neither is a property of the conversation.
#[derive(Clone, Copy, Debug)]
pub enum RetryKnob {
    /// `HARNESS_RETRY_ATTEMPTS=8`.
    Attempts,
    /// `HARNESS_RETRY_MAX_WAIT_SECS=30`.
    MaxWait,
    /// `HARNESS_REQUEST_TIMEOUT_SECS=120`. `0` disables the bound.
    Timeout,
}

impl RetryKnob {
    const ALL: [Self; 3] = [Self::Attempts, Self::MaxWait, Self::Timeout];

    /// The env var that carries this override.
    pub const fn var(self) -> &'static str {
        match self {
            Self::Attempts => RETRY_ATTEMPTS_ENV,
            Self::MaxWait => RETRY_MAX_WAIT_ENV,
            Self::Timeout => REQUEST_TIMEOUT_ENV,
        }
    }

    /// The override as the operator wrote it, or `None` when unset, blank,
    /// non-numeric or zero: `0` attempts would mean "never send the request",
    /// which no operator means by setting this.
    pub fn read_from_env(self) -> Option<u64> {
        std::env::var(self.var())
            .ok()
            .as_deref()
            .and_then(parse_positive::<u64>)
    }

    fn assign(self, options: &mut SessionOptions, value: u64) {
        match self {
            Self::Attempts => {
                if let Ok(value) = usize::try_from(value) {
                    options.retry_attempts = value;
                }
            }
            Self::MaxWait => options.retry_max_wait_secs = value,
            Self::Timeout => options.request_timeout_secs = value,
        }
    }
}

/// Raises the attempt budget for this process: `HARNESS_RETRY_ATTEMPTS=8`.
pub const RETRY_ATTEMPTS_ENV: &str = "HARNESS_RETRY_ATTEMPTS";

/// Widens the honoured `Retry-After`, in seconds: `HARNESS_RETRY_MAX_WAIT_SECS=30`.
pub const RETRY_MAX_WAIT_ENV: &str = "HARNESS_RETRY_MAX_WAIT_SECS";

/// Bounds how long an attempt may go without hearing from the provider:
/// `HARNESS_REQUEST_TIMEOUT_SECS=120`. `0` disables the bound.
pub const REQUEST_TIMEOUT_ENV: &str = "HARNESS_REQUEST_TIMEOUT_SECS";
