//! Compiles a worker's attempt-specific session rules and offered tool list.

use permissions::{Action, ActionKind, Policy, Rule, Verdict};

use crate::plan::Capability;

/// The worker's report channel.
///
/// This is not a capability a profile or a parent grant: the run gives every worker
/// one way to report, and a profile that had to repeat it would silently break the
/// channel for every persona that forgot (`code-reviewer.json` did). An explicit
/// `deny` still wins, because the profile's rules are read first.
const RUN_CHANNEL_TOOLS: &[&str] = &["mailbox_send"];

/// The session rules and offered tools for one attempt.
///
/// Without a named agent this is the capability's compile output, narrowed by the
/// tools this build can offer and by the orchestrator's rules — the historical
/// behaviour. An agent replaces the *read surface* with its own profile, because
/// that profile is the policy a user wrote for the task and `bounded_rules` has
/// already put the orchestrator's denies in front of it. The capability still
/// decides which tools are offered, and a write or no-tool capability keeps the
/// compiled rules: a write scope and an agent's allow-list cannot both be honoured
/// by concatenation, so that combination stays fail-closed.
///
/// The orchestrator's tool rules narrow by **denying**, not by asking. A worker has
/// no approver, so an `ask` could never be honoured; `bounded_rules` reads a
/// delegated child's gate the same way, carrying only its denies. The capability's
/// own `deny_tool("*")` tail still refuses anything it does not name.
pub(crate) fn attempt_policy(
    capability: Capability,
    compiled: Vec<Rule>,
    agent: &[Rule],
    parent: &Policy,
    available: &[String],
) -> (Vec<Rule>, Vec<String>) {
    let agent = match capability {
        Capability::RepoReadonly | Capability::WebReadonly => agent,
        Capability::RepoWrite | Capability::NoTools => &[],
    };
    let agent_policy = Policy::new().with_rules(agent.to_vec());
    let mut rules = compiled;
    let mut offered = Vec::new();
    // Capability tool allows name individual tools. Remove unavailable ones from the
    // session as well as the offer; the trailing wildcard refuses forced calls.
    rules.retain(|rule| {
        if rule.kind != ActionKind::Tool || !rule.is_allow() {
            return true;
        }
        let name = &rule.pattern;
        // Only a refusal removes a tool. The orchestrator's default profile says
        // `ask_tool("*")` for everything it never named, and reading that as a
        // refusal stripped `mailbox_send` from every worker. An error stays
        // fail-closed.
        let parent_refuses = !matches!(
            parent.allows(&Action::tool(name)),
            Ok(Verdict::Allowed | Verdict::Ask)
        );
        // A tool the agent does not mention is left to the capability; only a rule it
        // states can narrow the offer.
        let agent_allows = agent.is_empty()
            || matches!(
                agent_policy.allows(&Action::tool(name)),
                Ok(Verdict::Allowed)
            );
        if available.contains(name) && !parent_refuses && agent_allows {
            offered.push(name.clone());
            true
        } else {
            false
        }
    });
    if !agent.is_empty() {
        // `Tool` is allowed when no rule matches, so the profile needs its own tail.
        let mut profile = agent.to_vec();
        // A profile narrows the capability; it does not own the run channel. Re-add
        // it behind the profile's rules, so an explicit deny there still wins.
        for name in RUN_CHANNEL_TOOLS {
            if offered.iter().any(|offered| offered == name) {
                profile.push(Rule::allow_tool(*name));
            }
        }
        profile.push(Rule::deny_tool("*"));
        rules = profile;
    }
    (rules, offered)
}
