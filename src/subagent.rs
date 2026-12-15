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
use store::Session;

use app::config::{AgentsConfig, load_config};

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
    /// Returns `(name, base_url, dialect)`; `base_url` is empty when the named
    /// provider is not saved. The dialect travels with the endpoint because a
    /// child on a *different* provider speaks that provider's protocol — a
    /// delegation to an Anthropic provider from an OpenAI-compatible parent would
    /// otherwise POST its Messages body at `/chat/completions`.
    fn provider(
        &self,
        request: &SubagentRequest,
        agent: Option<&agents::Agent>,
        parent: &Session,
    ) -> (String, String, chat::Dialect) {
        let name = request
            .provider
            .clone()
            .or_else(|| agent.and_then(|agent| agent.provider.clone()))
            .unwrap_or_else(|| parent.provider.clone());

        if name == parent.provider {
            // Same provider: keep the parent's base URL even if it is no longer in
            // the config file (a resumed session can outlive a removed entry), and
            // keep the parent's dialect for the same reason — the row is the
            // authority on which protocol that endpoint speaks.
            return (
                name,
                parent.base_url.clone(),
                chat::Dialect::parse(&parent.dialect),
            );
        }
        match self.config.get(&name) {
            Some(provider) => (name, provider.base_url.clone(), provider.dialect()),
            None => (name, String::new(), chat::Dialect::OpenAi),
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

/// The rules a child runs under: the agent's own, bounded by the parent's.
///
/// Lives in `permissions` because a sub-agent and a swarm worker both need the same
/// composition, and two copies would be two policies. Re-exported here so the
/// delegation host's call site and its tests keep one name.
pub use permissions::bounded_rules;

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

        let (provider, base_url, dialect) = self.provider(request, agent.as_ref(), parent);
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
            &parent.cwd,
        );

        Ok(SubagentTarget {
            provider,
            base_url,
            api_key,
            model,
            dialect,
            agent: request.agent.clone(),
            system_prompt: agent
                .as_ref()
                .map(|agent| agent.system_prompt.clone())
                .unwrap_or_default(),
            // A skill is readable by now (`skill_read_rules` in the scope below),
            // but its path is absolute and outside the child's cwd, so the prompt
            // has to name it. `None` when nothing is installed.
            skills: commands::SkillStore::default()
                .ok()
                .and_then(|skills| skills.hint())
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