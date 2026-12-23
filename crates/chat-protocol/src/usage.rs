//! Provider-reported token counts and running totals.

use serde::{Deserialize, Serialize};

/// Provider-reported token counts for one request. `total` sums input and output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    /// Tokens the provider charged for the request (the whole history sent).
    #[serde(default)]
    pub input: u64,
    /// Tokens it charged for the reply, reasoning included where the provider
    /// counts it (OpenAI-compatible APIs do).
    #[serde(default)]
    pub output: u64,
    /// Optional diagnostic breakdown. Never add it to the billable total.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
}
impl TokenUsage {
    pub fn new(input: u64, output: u64) -> Self {
        Self {
            input,
            output,
            reasoning: None,
        }
    }

    pub fn total(&self) -> u64 {
        self.input.saturating_add(self.output)
    }

    /// Whether the provider actually reported anything. An absent count and a
    /// zero mean different things to a cost report, so a gateway that omits
    /// `usage` is skipped rather than recorded as a free request.
    pub fn is_reported(&self) -> bool {
        self.input > 0 || self.output > 0
    }

    pub fn merge(&mut self, other: TokenUsage) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        if let Some(tokens) = other.reasoning {
            self.reasoning = Some(self.reasoning.unwrap_or_default().saturating_add(tokens));
        }
    }
}

/// Running totals for one session (or for the whole database, when summed).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageTotals {
    /// Requests that reported usage, not messages: every tool round is another
    /// request, and a per-request average needs this.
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

impl From<TokenUsage> for UsageTotals {
    fn from(usage: TokenUsage) -> Self {
        let mut totals = Self::default();
        totals.add(usage);
        totals
    }
}

impl std::ops::AddAssign<TokenUsage> for UsageTotals {
    fn add_assign(&mut self, usage: TokenUsage) {
        self.add(usage);
    }
}
