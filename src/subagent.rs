//! The binary's side of delegation: which provider, model, persona, and rules a
//! sub-agent runs with.
//!
//! `crates/chat` owns the conversation (the child session, the nested loop, the
//! report); this module owns the *decisions*, because they need state the chat
//! crate deliberately does not have: the provider table in
//! `~/.agents/config.json`, the agent definitions in `~/.agents/agents/`, and the
//! API keys those providers carry.
//!
//! The rule that shapes everything here: **a sub-agent may never do more than the
//! session that delegated to it.** Naming a permissive agent is a normal thing for
//! a model to try, so the combination is enforced in code — the parent's denies
//! are re-applied on top of the agent's rules — rather than left to the prompt.

use anyhow::{Context, Result};
use chat::{SubagentHost, SubagentRequest, SubagentTarget};
use permissions::{Decision, Rule};
use store::Session;

use crate::config::{AgentsConfig, ProviderConfig, load_config};

/// Resolves delegations against the saved providers and installed agents.
pub struct HarnessSubagentHost {
    config: AgentsConfig,
}

impl HarnessSubagentHost {
    /// Reads `~/.agents/config.json` once. A missing file is not an error: a
    /// delegation that needs a provider it cannot find reports that when it runs.
    pub fn load() -> Self {
        let config = load_config().unwrap_or_else(|error| {
            eprintln!("warning: could not read the provider list for sub-agents: {error}");
            AgentsConfig::new()
        });
        Self { config }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn with_config(config: AgentsConfig) -> Self {
        Self { config }
    }

    /// The provider a delegation should use: the request's choice, then the
    /// agent's preference, then the parent's.
    ///
    /// Returns `(name, base_url)`; `base_url` is empty when the named provider is
    /// not saved.
    fn provider(
        &self,
        request: &SubagentRequest,
        agent: Option<&agents::Agent>,
        parent: &Session,
    ) -> (String, String) {
        let name = request
            .provider
            .clone()
            .or_else(|| agent.and_then(|agent| agent.provider.clone()))
            .unwrap_or_else(|| parent.provider.clone());

        if name == parent.provider {
            // Same provider: keep the parent's base URL even if it is no longer in
            // the config file (a resumed session can outlive a removed entry).
            return (name, parent.base_url.clone());
        }
        match self.config.get(&name) {
            Some(ProviderConfig { base_url, .. }) => (name, base_url.clone()),
            None => (name, String::new()),
        }
    }

    /// The model a delegation should use: the request's choice, then the agent's
    /// preference, then the parent's.
    fn model(
        &self,
        request: &SubagentRequest,
        agent: Option<&agents::Agent>,
        parent: &Session,
    ) -> String {
        request
            .model
            .clone()
            .or_else(|| agent.and_then(|agent| agent.model.clone()))
            .unwrap_or_else(|| parent.model.clone())
    }
}

/// The rules a sub-agent runs under: the agent's own, bounded by the parent's.
///
/// Three cases, and the middle one is the point:
///
/// - The parent has **no** rules: it is unrestricted, so the agent's rules are
///   used as they are. (Schedules and tests create sessions this way.)
/// - The parent **is** restricted: its deny rules are re-applied at the front, so
///   naming an agent cannot widen the session. Only denies are carried over: the
///   agent's own list already decides what it may do, and inheriting the parent's
///   allows would hand a read-only explorer a writer's permissions.
/// - The parent is restricted and the agent has **no** rules: an empty list means
///   *unrestricted* to `chat::run_turn`, so the parent's rules are used instead of
///   leaving the child open.
pub fn bounded_rules(parent: &[Rule], agent: &[Rule]) -> Vec<Rule> {
    if parent.is_empty() {
        return agent.to_vec();
    }
    if agent.is_empty() {
        return parent.to_vec();
    }
    let mut rules: Vec<Rule> = parent
        .iter()
        .filter(|rule| rule.decision == Decision::Deny)
        .cloned()
        .collect();
    rules.extend(agent.iter().cloned());
    rules
}

impl SubagentHost for HarnessSubagentHost {
    fn resolve(&self, request: &SubagentRequest, parent: &Session) -> Result<SubagentTarget> {
        let agent = if request.agent.is_empty() {
            None
        } else {
            let store = agents::AgentStore::open().context("opening the agent directory")?;
            Some(store.get(&request.agent)?.ok_or_else(|| {
                anyhow::anyhow!(
                    "no agent called '{}'; /agents lists the installed ones. Omit 'agent' to run \
                     with the tools this session already has.",
                    request.agent
                )
            })?)
        };

        let (provider, base_url) = self.provider(request, agent.as_ref(), parent);
        if base_url.trim().is_empty() {
            anyhow::bail!(
                "provider '{provider}' is not in ~/.agents/config.json; add it with /provider or \
                 name a provider this machine already has"
            );
        }
        // A same-provider child needs the parent's key, and the store has no keys,
        // so the host reports an empty one and `run_subagent` passes the parent's.
        let api_key = if provider == parent.provider {
            String::new()
        } else {
            self.config
                .get(&provider)
                .map(|provider| provider.key.clone())
                .unwrap_or_default()
        };
        let model = self.model(request, agent.as_ref(), parent);
        let permissions = bounded_rules(
            &parent.permissions,
            agent
                .as_ref()
                .map(|agent| agent.permissions.as_slice())
                .unwrap_or(&[]),
        );

        Ok(SubagentTarget {
            provider,
            base_url,
            api_key,
            model,
            agent: request.agent.clone(),
            system_prompt: agent
                .as_ref()
                .map(|agent| agent.system_prompt.clone())
                .unwrap_or_default(),
            permissions,
        })
    }
}

/// Installs the host. Called once at startup, before any turn can run.
pub fn install() {
    // A second call (a test installing its own, or a future embedding host) is
    // ignored rather than fatal: the host is resolved once per process.
    chat::set_subagent_host(HarnessSubagentHost::load());
}