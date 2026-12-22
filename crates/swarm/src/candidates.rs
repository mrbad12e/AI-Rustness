//! What this machine can actually run, so a plan naming something absent is refused
//! before it is stored.
//!
//! The value is passed in rather than read from `$HOME` here: this crate must be
//! testable without an agent directory, and the caller (the binary) is the one that
//! knows which providers hold a credential. That is the same split `mentions` uses
//! for `@agent`/`@skill` lookup.
//!
//! Models are per provider, not global, because a model id names a model *on* an
//! endpoint: `gpt-4o` on one gateway and on another may differ in context window and
//! price, and a model its provider does not serve is a 404 that costs a whole task.

use std::collections::BTreeMap;

/// The installed providers, their models, and agents a plan may name.
///
/// The default is **empty**, so a caller that forgets to fill this in refuses every
/// plan that names a provider, a model or an agent instead of accepting anything.
/// Fail-closed is the only safe default here: an empty list that meant "no
/// restriction" would turn a wiring mistake into an unknown model being launched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Candidates {
    /// Saved provider names (`~/.agents/credential/config.json` keys), matched
    /// exactly: a key is what the request's base URL and credential are looked up by.
    pub providers: Vec<String>,
    /// Installed agent names (`~/.agents/agents/<name>.json`), matched exactly.
    pub agents: Vec<String>,
    /// The models each provider serves, keyed by the provider name above.
    ///
    /// Empty for a provider whose model list is unknown: the validator then accepts
    /// a model name it cannot check, because refusing every model on a provider that
    /// does not advertise them would make that provider unusable. A provider with a
    /// non-empty list is exact — naming anything outside it is refused.
    pub models: BTreeMap<String, Vec<String>>,
}

impl Candidates {
    pub fn new(providers: Vec<String>, agents: Vec<String>) -> Self {
        Self {
            providers,
            agents,
            models: BTreeMap::new(),
        }
    }

    /// The same candidates with the models each provider serves attached.
    pub fn with_models(mut self, models: BTreeMap<String, Vec<String>>) -> Self {
        self.models = models;
        self
    }

    pub fn knows_provider(&self, name: &str) -> bool {
        self.providers.iter().any(|known| known == name)
    }

    pub fn knows_agent(&self, name: &str) -> bool {
        self.agents.iter().any(|known| known == name)
    }

    /// Whether `provider` may run `model`.
    ///
    /// A provider with no recorded model list — or an empty one — accepts any
    /// non-empty model: "we did not ask" must not read as "it has none". A provider
    /// with a non-empty list is exact.
    pub fn knows_model(&self, provider: &str, model: &str) -> bool {
        match self.models.get(provider) {
            Some(models) if !models.is_empty() => models.iter().any(|known| known == model),
            _ => true,
        }
    }

    /// The models recorded for one provider, if any.
    pub fn models_for(&self, provider: &str) -> &[String] {
        self.models.get(provider).map(Vec::as_slice).unwrap_or(&[])
    }
}
