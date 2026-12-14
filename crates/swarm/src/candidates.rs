//! What this machine can actually run, so a plan naming something absent is refused
//! before it is stored.
//!
//! The value is passed in rather than read from `$HOME` here: this crate must be
//! testable without an agent directory, and the caller (the binary) is the one that
//! knows which providers hold a credential. That is the same split `mentions` uses
//! for `@agent`/`@skill` lookup.

/// The installed providers and agents a plan may name.
///
/// The default is **empty**, so a caller that forgets to fill this in refuses every
/// plan that names a provider or an agent instead of accepting anything. Fail-closed
/// is the only safe default here: an empty list that meant "no restriction" would
/// turn a wiring mistake into an unknown model being launched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Candidates {
    /// Saved provider names (`~/.agents/credential/config.json` keys), matched
    /// exactly: a key is what the request's base URL and credential are looked up by.
    pub providers: Vec<String>,
    /// Installed agent names (`~/.agents/agents/<name>.json`), matched exactly.
    pub agents: Vec<String>,
}

impl Candidates {
    pub fn new(providers: Vec<String>, agents: Vec<String>) -> Self {
        Self { providers, agents }
    }

    pub fn knows_provider(&self, name: &str) -> bool {
        self.providers.iter().any(|known| known == name)
    }

    pub fn knows_agent(&self, name: &str) -> bool {
        self.agents.iter().any(|known| known == name)
    }
}
