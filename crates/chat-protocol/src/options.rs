//! Per-session request options: what is persisted, and what only the running
//! binary may decide.

use serde::{Deserialize, Serialize};

use crate::parse_positive;

/// "auto" is the only tool choice this harness uses.
pub const DEFAULT_TOOL_CHOICE: &str = "auto";

/// How many times one model request is attempted before the turn gives up.
///
/// Twelve, because the budget has to outlast a provider's *minute*: a free tier
/// that allows N requests per minute reopens its window once per 60 s, and the
/// backoff in `chat::retry` (1s, 2s, 4s, then 8s) spends 71 s over eleven waits —
/// the smallest budget that crosses a window boundary instead of spending itself
/// inside one. Five attempts landed in the same window and the turn stopped,
/// leaving the user to type "continue" to keep the conversation going.
pub const DEFAULT_RETRY_ATTEMPTS: usize = 12;

/// More attempts than this is not a retry budget, it is a hung turn.
pub const MAX_RETRY_ATTEMPTS: usize = DEFAULT_RETRY_ATTEMPTS;

/// The longest single wait a provider's `Retry-After` may impose, in seconds.
///
/// Obeying the header is the point, but one that asks for an hour is asking to hang
/// an interactive turn: the wait is clamped and the next attempt may fail, which
/// beats a frozen UI and is what `TurnReport::failure` reports.
pub const DEFAULT_RETRY_MAX_WAIT_SECS: u64 = 15;

/// Even a deliberately widened budget cannot ask for a wait past this.
pub const MAX_RETRY_MAX_WAIT_SECS: u64 = 60;

/// How long one attempt may go without hearing from the provider, in seconds.
///
/// Ten minutes, because this bounds *silence*, not work: a non-streaming
/// completion legitimately thinks for minutes before the first byte. The same value
/// bounds the gap between two SSE chunks, where a stream this quiet is dead.
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 600;

/// A bound of zero is "no silence bound at all"; past this it is not a timeout.
pub const MAX_REQUEST_TIMEOUT_SECS: u64 = 3_600;

/// Persisted per-session request options. Old rows default missing fields.
///
/// The retry budget and the timeout are deliberately **not persisted**: they
/// describe the network the *running binary* sees, so writing them into
/// `options_json` would freeze a resumed session on the budget of whichever build
/// last saved it. A resumed session gets the current default instead.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SessionOptions {
    /// Extended thinking is the default mode; `--no-thinking` turns it off.
    #[serde(default = "default_thinking")]
    pub thinking: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ThinkingEffort>,
    /// From the provider's `type` in `~/.agents/credential/config.json`; `None`
    /// infers it from the dialect, base URL and model. It describes the endpoint
    /// the conversation was created against, so it survives a resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_adapter: Option<ReasoningAdapter>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default = "default_tool_choice")]
    pub tool_choice: String,
    /// `default = …` is load-bearing *with* `skip`: a skipped field otherwise
    /// deserializes to `usize::default()`, which is 0 attempts and no retry at
    /// all, silently reintroducing the bug the budget exists for.
    #[serde(skip, default = "default_retry_attempts")]
    pub retry_attempts: usize,
    #[serde(skip, default = "default_retry_max_wait_secs")]
    pub retry_max_wait_secs: u64,
    #[serde(skip, default = "default_request_timeout_secs")]
    pub request_timeout_secs: u64,
    /// An output ceiling for this session's requests, when one is needed.
    ///
    /// Not persisted either: a swarm attempt sets it so a looping worker stops at a
    /// number the coordinator can see, instead of at the provider's own ceiling
    /// minutes later.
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
            reasoning_adapter: None,
            stream: true,
            tool_choice: default_tool_choice(),
            retry_attempts: default_retry_attempts(),
            retry_max_wait_secs: default_retry_max_wait_secs(),
            request_timeout_secs: default_request_timeout_secs(),
            max_output_tokens: None,
        }
    }
}

/// How hard a reasoning model should think, as one ordered vocabulary.
///
/// The union of what providers name: OpenAI `none..max` depending on the model,
/// Anthropic `low..max`, Gemini `MINIMAL..XHIGH`, DeepSeek `low/high/max`. A level
/// here may still be unsupported by a given endpoint; translating and clamping it
/// is the dialect's job. The ordering is load-bearing: clamping picks a neighbour
/// by position, never by name.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingEffort {
    /// No reasoning at all. Only some models accept it.
    None,
    /// The smallest reasoning step (OpenAI `minimal`).
    Minimal,
    Low,
    Medium,
    High,
    /// Long-horizon agentic work (OpenAI/Gemini `xhigh`).
    Xhigh,
    /// The provider's own ceiling.
    Max,
}

impl ThinkingEffort {
    /// Every level, least to most. Front ends build their help and validate input
    /// from this list instead of repeating the names.
    pub const ALL: [Self; 7] = [
        Self::None,
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Max,
    ];

    /// The level's canonical spelling, which is also its serde name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    /// Parses a canonical name (case-insensitive, surrounding blanks ignored).
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|level| level.as_str() == value)
    }

    /// Position in [`Self::ALL`], for clamping by distance.
    pub fn rank(self) -> usize {
        self as usize
    }
}

impl std::fmt::Display for ThinkingEffort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which request shape the reasoning adapter should use.
///
/// A provider's `type` field already selects the wire dialect (`openai`,
/// `responses`, `anthropic`, `gemini`), but some deployments need a different
/// reasoning spelling than their dialect implies: an Ollama or LM Studio server
/// takes `chat_template_kwargs`, an OpenAI-compatible relay takes
/// `reasoning_effort`, and a router may advertise effort values to forward
/// unchanged. Naming an adapter is explicit; old files that only say
/// `"openai-compatible"` still get inferred selection.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ReasoningAdapter {
    /// Legacy OpenAI-compatible `chat_template_kwargs.thinking`.
    Legacy,
    /// OpenAI's Chat Completions `reasoning_effort` field.
    ReasoningEffort,
    /// A template with `enable_thinking`, with no effort levels.
    EnableThinking,
    /// DeepSeek's `chat_template_kwargs.thinking` switch.
    Thinking,
    /// Nemotron's `enable_thinking` and single `medium_effort` flag.
    Nemotron,
    /// No reasoning fields are supported; the request is sent unchanged.
    Unsupported,
}

impl ReasoningAdapter {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "legacy" | "chat-template" | "openai-compatible" => Some(Self::Legacy),
            "reasoning-effort" | "reasoning_effort" | "openai" => Some(Self::ReasoningEffort),
            "enable-thinking" | "enable_thinking" | "qwen" => Some(Self::EnableThinking),
            "thinking" | "deepseek" => Some(Self::Thinking),
            "nemotron" | "nemotron35" | "nvidia" => Some(Self::Nemotron),
            "unsupported" | "none" => Some(Self::Unsupported),
            _ => None,
        }
    }
}

impl SessionOptions {
    /// Applies a level word from the CLI, a slash command or an agent file.
    ///
    /// Three words are not levels: `default` clears the level, `off` turns thinking
    /// off, and `on` turns it back on at the saved level. Naming any level also
    /// enables thinking, since asking for `high` while thinking is off would
    /// otherwise be silently ignored.
    pub fn set_effort(&mut self, value: &str) -> Result<(), String> {
        let value = value.trim().to_ascii_lowercase();
        match value.as_str() {
            "default" => self.effort = None,
            "off" => self.thinking = false,
            "on" => self.thinking = true,
            _ => match ThinkingEffort::parse(&value) {
                Some(level) => {
                    self.effort = Some(level);
                    self.thinking = true;
                }
                None => return Err(self.effort_error()),
            },
        }
        Ok(())
    }

    /// The one message describing what `set_effort` accepts, built from
    /// [`ThinkingEffort::ALL`] so a new level cannot be forgotten here.
    pub fn effort_error(&self) -> String {
        let levels = ThinkingEffort::ALL
            .iter()
            .map(|level| level.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!("effort must be one of {levels}, on, off or default")
    }

    /// The level the provider actually receives: `None` while thinking is off,
    /// because the switch wins over any saved level.
    pub fn effective_effort(&self) -> Option<ThinkingEffort> {
        self.effort.filter(|_| self.thinking)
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
    /// The stored `0` is the only way to say "wait as long as the provider asks",
    /// which is opt-in because a `Retry-After: 3600` obeyed by default is an
    /// hour-long frozen turn.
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
    /// Called once where options are loaded, so every path — the chat turn,
    /// compaction, an agent's background completion — reads the same budget. An
    /// ignored value is left as it was, so an env var typo cannot disable retrying.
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
/// patience than a paid one — and neither belongs to the conversation.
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
    /// non-numeric or zero.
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