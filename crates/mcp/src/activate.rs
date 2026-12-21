//! What `@mcp:<name>` does to a session, as a pure function.
//!
//! Activation is deliberately **session-scoped and additive**: mentioning a
//! server allows that server's tools for the rest of the session, and nothing is
//! restored afterwards. There is no save/restore pair because there is nothing to
//! restore — the sub-agent path that inspired this design (`bounded_rules`) also
//! never mutates the parent, it *carries* a different rule set into a child run.
//! A swap-and-restore would have to write the session row twice per turn, and a
//! crash between the writes would leave MCP permissions persisted on a session
//! that never asked for them again.
//!
//! Two limits keep the grant honest:
//!
//! * **Per tool, never per prefix.** The rules name the aliases the user was shown,
//!   so a server cannot execute a tool whose description never reached the
//!   transcript. A `mcp__server__*` wildcard would hand the model an
//!   attacker-controlled description it had never been shown — the injection
//!   surface `.agents/knowledge/mcp-security-and-consent.md` exists to prevent.
//! * **Narrowings apply.** A manifest may deny or ask; those rules are evaluated
//!   before the grants (`crates/chat/src/turn/policy.rs` prepends the vault, then
//!   the grants ride with the session's own list, so a manifest's deny is placed
//!   ahead of the aliases added here).

use permissions::{Rule, Verdict};

use crate::convert::{McpTool, alias};

/// The rules a mention adds to the session, plus how many tools it covers.
#[derive(Debug, Clone, Default)]
pub struct Activation {
    /// Rules to prepend to the session's list: one allow per tool, then the
    /// manifest's narrowings.
    pub rules: Vec<Rule>,
    /// The aliases the grant covers, in the order the server listed them.
    pub aliases: Vec<String>,
}

/// Build the rules that activating `server` adds, given the tools it just listed
/// and any narrowing rules its manifest declares.
///
/// The policy is first-match-wins, so the narrowings come **first**: a manifest's
/// `Deny` placed after the per-tool allows could never fire.
pub fn session_rules(server: &str, tools: &[McpTool], narrowings: &[Rule]) -> Activation {
    let mut aliases = Vec::with_capacity(tools.len());
    let mut rules = Vec::with_capacity(tools.len() + narrowings.len());

    rules.extend(narrowings.iter().cloned());
    for tool in tools {
        let name = alias(server, &tool.name);
        // A pre-emptive `allow` beats `ask_tool("*")`, which is the whole point of
        // the mention: one decision per server instead of one per call.
        rules.push(Rule::allow_tool(name.clone()));
        aliases.push(name);
    }

    Activation { rules, aliases }
}

/// A manifest's narrowings, filtered to the ones that can actually take effect.
///
/// Only the tool axis is meaningful here: a stdio server has no path, command, or
/// URL the harness can attribute, so a `deny_command` from a manifest would be a
/// rule that can never match what it looks like it protects.
pub fn tool_narrowings(narrowings: &[Rule]) -> Vec<Rule> {
    narrowings
        .iter()
        .filter(|rule| rule.kind == permissions::ActionKind::Tool)
        .cloned()
        .collect()
}

/// Whether activating this server would actually change anything: a server with no
/// tools has no permission to grant, and a server whose every tool is denied is
/// worth reporting rather than silently "activated".
///
/// `activation.rules` already carries the narrowings, which is why they are not
/// passed again here.
pub fn is_useful(activation: &Activation) -> bool {
    if activation.aliases.is_empty() {
        return false;
    }
    let policy = permissions::Policy::new().with_rules(activation.rules.clone());
    activation.aliases.iter().any(|name| {
        // `allows` is a `Result`; an error is a policy that cannot answer, which
        // must not read as "allowed".
        matches!(
            policy.allows(&permissions::Action::tool(name.clone())),
            Ok(Verdict::Allowed)
        )
    })
}

/// Whether the mention's grant was already in place, so a second `@mcp:<name>` in
/// the same session adds nothing and can skip the session-row write.
pub fn already_active(existing: &[Rule], activation: &Activation) -> bool {
    !activation.aliases.is_empty()
        && activation.aliases.iter().all(|alias| {
            existing.iter().any(|rule| {
                rule.is_allow()
                    && rule.kind == permissions::ActionKind::Tool
                    && &rule.pattern == alias
            })
        })
}

/// A one-line summary of what a mention granted, for the transcript.
pub fn summary(server: &str, activation: &Activation, origin: &str) -> String {
    let count = activation.aliases.len();
    let tools = if count == 1 { "tool" } else { "tools" };
    format!("mcp: activated '{server}' ({origin}) — {count} {tools} allowed for this session")
}
