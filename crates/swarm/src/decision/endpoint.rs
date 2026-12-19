//! Host-owned decision endpoint resolution contracts.
//!
//! The swarm crate never reads credential files. A front end implements
//! [`DecisionEndpointResolver`] and returns an endpoint only after resolving a
//! named provider to saved credentials and its configured dialect.

use anyhow::{Result, ensure};
use chat_protocol::ThinkingEffort;
use store::Session;

/// Selected provider/model pair before credential resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointSelection {
    pub provider: String,
    pub model: String,
    pub effort: Option<ThinkingEffort>,
}

/// Host-resolved endpoint with secret kept in runtime memory only.
#[derive(Debug, Clone)]
pub struct ResolvedEndpoint {
    pub session: Session,
    pub api_key: String,
}

/// Resolve configured credentials and dialect without allowing the model or roster
/// to select an endpoint.
pub trait DecisionEndpointResolver: Send + Sync {
    fn resolve(&self, selection: &EndpointSelection) -> Result<ResolvedEndpoint>;
}

/// Resolve explicit settings as a pair, or inherit the root session endpoint.
///
/// The Nemotron default is intentionally explicit rather than a silent provider
/// fallback: hosts may use [`nemotron_default`] when opting into the decision layer;
/// callers that do not configure it inherit their root endpoint unchanged.
pub fn select_endpoint(
    provider: Option<&str>,
    model: Option<&str>,
    effort: Option<ThinkingEffort>,
    root: &Session,
) -> Result<EndpointSelection> {
    ensure!(
        provider.is_some() == model.is_some(),
        "decision provider and model must be configured together"
    );
    let (provider, model) = match (provider, model) {
        (Some(provider), Some(model)) => (provider, model),
        (None, None) => (root.provider.as_str(), root.model.as_str()),
        _ => anyhow::bail!("decision provider and model must be configured together"),
    };
    ensure!(
        !provider.trim().is_empty() && !model.trim().is_empty(),
        "decision provider and model must not be empty"
    );
    Ok(EndpointSelection {
        provider: provider.to_string(),
        model: model.to_string(),
        effort,
    })
}

/// The requested default decision endpoint for this project: NVIDIA Nemotron 3.5
/// Decision 8B. It still must be resolved by the host and requires a saved `nvidia`
/// credential; there is no provider fallback.
pub fn nemotron_default() -> EndpointSelection {
    EndpointSelection {
        provider: "nvidia".to_string(),
        model: "nvidia/nemotron-3.5-decision-8b".to_string(),
        effort: None,
    }
}

/// Build a session target for a resolved decision endpoint. The host fills in
/// the base URL and dialect; provider and model stay the selected pair so the
/// decision request can verify the resolver did not change them.
pub fn session_for(
    selection: &EndpointSelection,
    base_url: &str,
    dialect: &str,
    cwd: &str,
) -> Session {
    Session {
        id: String::new(),
        title: "swarm decision".into(),
        provider: selection.provider.clone(),
        base_url: base_url.to_string(),
        model: selection.model.clone(),
        dialect: dialect.to_string(),
        cwd: cwd.to_string(),
        system_prompt: String::new(),
        options_json: "{}".into(),
        context_summary: String::new(),
        compacted_until: -1,
        context_window: 0,
        permissions: Vec::new(),
        sandbox_grants: Vec::new(),
        parent_id: String::new(),
        agent: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> Session {
        Session {
            id: "root-session".into(),
            title: "root".into(),
            provider: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-5".into(),
            dialect: "openai".into(),
            cwd: "/tmp".into(),
            system_prompt: String::new(),
            options_json: "{}".into(),
            context_summary: String::new(),
            compacted_until: -1,
            context_window: 0,
            permissions: vec![],
            sandbox_grants: vec![],
            parent_id: String::new(),
            agent: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn explicit_pair_wins_and_incomplete_pair_is_rejected() {
        let root = root();
        let selected = select_endpoint(
            Some("nvidia"),
            Some("nvidia/nemotron-3.5-decision-8b"),
            None,
            &root,
        )
        .unwrap();
        assert_eq!(selected.provider, "nvidia");
        assert_eq!(selected.model, "nvidia/nemotron-3.5-decision-8b");
        assert!(select_endpoint(Some("nvidia"), None, None, &root).is_err());
    }

    #[test]
    fn absent_pair_inherits_root_and_nemotron_default_is_named_explicitly() {
        let selected = select_endpoint(None, None, None, &root()).unwrap();
        assert_eq!(
            (selected.provider.as_str(), selected.model.as_str()),
            ("openai", "gpt-5")
        );
        let default = nemotron_default();
        assert_eq!(default.provider, "nvidia");
        assert_eq!(default.model, "nvidia/nemotron-3.5-decision-8b");
    }
}
