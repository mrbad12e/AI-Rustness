//! Host-selected decision settings and the installed decision layer.
//!
//! The defaults select NVIDIA Nemotron 3.5 Decision 8B explicitly. A host that
//! configures `[swarm.decision]` supplies its own settings; credentials are
//! resolved by the host through [`DecisionEndpointResolver`].

use std::sync::OnceLock;

use anyhow::{Result, ensure};
use chat_protocol::ThinkingEffort;
use serde::{Deserialize, Serialize};
use store::Session;

use super::endpoint::{DecisionEndpointResolver, EndpointSelection, select_endpoint};

pub const DEFAULT_PROVIDER: &str = "nvidia";
pub const DEFAULT_MODEL: &str = "nvidia/nemotron-3.5-decision-8b";

/// Which HTTP shape the decision turn uses. `Chat` sends `/v1/chat/completions`
/// with a JSON schema. `Decisions` sends `/v1/decisions` with typed choices and
/// maps the selected choice back to a coordinator action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionWire {
    Chat,
    Decisions,
}

/// Typed decision-engine settings. User settings may tighten, never raise, the
/// hard envelopes in [`DecisionSettings::validate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionSettings {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<ThinkingEffort>,
    pub wire: Option<DecisionWire>,
    pub max_rounds: u32,
    pub max_replans: u32,
    pub max_retries_per_task: u32,
}

impl Default for DecisionSettings {
    fn default() -> Self {
        Self {
            provider: Some(DEFAULT_PROVIDER.to_string()),
            model: Some(DEFAULT_MODEL.to_string()),
            effort: None,
            wire: None,
            max_rounds: 20,
            max_replans: 2,
            max_retries_per_task: 2,
        }
    }
}

impl DecisionSettings {
    /// Reject incomplete endpoints, missing credentials, unsupported limits.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.provider.is_some() == self.model.is_some(),
            "decision provider and model must be configured together"
        );
        ensure!(
            !self.provider.as_deref().is_some_and(str::is_empty)
                && !self.model.as_deref().is_some_and(str::is_empty),
            "decision provider and model must not be empty"
        );
        ensure!(
            (1..=100).contains(&self.max_rounds),
            "swarm.decision.max_rounds must be between 1 and 100"
        );
        ensure!(
            self.max_replans <= 10,
            "swarm.decision.max_replans must be between 0 and 10"
        );
        ensure!(
            self.max_retries_per_task <= 10,
            "swarm.decision.max_retries_per_task must be between 0 and 10"
        );
        ensure!(
            self.max_replans < self.max_rounds,
            "swarm.decision.max_replans must be below max_rounds"
        );
        Ok(())
    }

    /// Resolve the provider/model pair, or inherit the root endpoint.
    pub fn selection(&self, root: &Session) -> Result<EndpointSelection> {
        select_endpoint(
            self.provider.as_deref(),
            self.model.as_deref(),
            self.effort,
            root,
        )
    }

    /// Which HTTP shape the decision turns use for `model`. An explicit `wire`
    /// setting wins; otherwise the Nemotron Decision default uses the decisions
    /// endpoint and every other model keeps the chat-completions path.
    pub fn wire(&self, model: &str) -> DecisionWire {
        self.wire.unwrap_or_else(|| {
            if model == DEFAULT_MODEL {
                DecisionWire::Decisions
            } else {
                DecisionWire::Chat
            }
        })
    }
}

/// The host-installed decision layer: settings plus the only credential access
/// point. One process installs one; first call wins.
pub struct InstalledDecision {
    pub settings: DecisionSettings,
    pub resolver: Box<dyn DecisionEndpointResolver>,
}

static INSTALLED: OnceLock<InstalledDecision> = OnceLock::new();

/// Installs the decision layer at startup. Returns `Err` when the settings are
/// invalid, or when a layer was already installed.
pub fn install(
    settings: DecisionSettings,
    resolver: Box<dyn DecisionEndpointResolver>,
) -> Result<(), String> {
    settings.validate().map_err(|error| format!("{error:#}"))?;
    INSTALLED
        .set(InstalledDecision { settings, resolver })
        .map_err(|_| "a swarm decision layer is already installed".to_string())
}

/// The installed decision layer, when the host opted into it.
pub fn installed() -> Option<&'static InstalledDecision> {
    INSTALLED.get()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_names_nemotron_and_rejects_invalid_settings() {
        let settings = DecisionSettings::default();
        settings.validate().unwrap();
        assert_eq!(settings.provider.as_deref(), Some("nvidia"));
        assert_eq!(settings.model.as_deref(), Some(DEFAULT_MODEL));
        assert_eq!(settings.wire(DEFAULT_MODEL), DecisionWire::Decisions);
        assert_eq!(
            settings.wire("nvidia/nemotron-3.5-bolt-e4b"),
            DecisionWire::Chat
        );
        let forced_chat = DecisionSettings {
            wire: Some(DecisionWire::Chat),
            ..settings.clone()
        };
        assert_eq!(forced_chat.wire(DEFAULT_MODEL), DecisionWire::Chat);

        let incomplete = DecisionSettings {
            provider: Some("nvidia".into()),
            model: None,
            ..settings.clone()
        };
        assert!(incomplete.validate().is_err());
        let zero = DecisionSettings {
            max_rounds: 0,
            ..settings.clone()
        };
        assert!(zero.validate().is_err());
        let replans = DecisionSettings {
            max_rounds: 2,
            max_replans: 2,
            ..settings
        };
        assert!(replans.validate().is_err());
    }
}
