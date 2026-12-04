//! Tests for the binary's sub-agent host: how a delegation's rules are chosen.
//!
//! `bounded_rules` is the one decision that can turn a delegation into a privilege
//! escalation, so it is tested on its own rather than only through an HTTP call
//! that the offline suite cannot make.

use permissions::{Action, Decision, Policy, Rule, Verdict};

use crate::subagent::bounded_rules;

fn allows(rules: &[Rule], action: &Action) -> Verdict {
    Policy::new().with_rules(rules.to_vec()).allows(action).unwrap()
}

#[test]
fn an_unrestricted_parent_takes_the_agent_rules_as_they_are() {
    let agent = vec![Rule::allow_read("src/**"), Rule::deny_write("*")];
    let bounded = bounded_rules(&[], &agent, "/repo");
    assert_eq!(bounded, agent);
}

#[test]
fn a_restricted_parent_keeps_its_denies_even_when_the_agent_allows() {
    use permissions::Decision;
    // The agent is permissive; the parent denied the network. Naming the agent
    // must not hand the child a capability the parent did not have.
    let parent = vec![Rule::deny_network("**"), Rule::allow_read("src/**")];
    let agent = vec![Rule::allow_network("**"), Rule::allow_read("**")];
    let bounded = bounded_rules(&parent, &agent, "/repo");

    assert_eq!(
        allows(&bounded, &Action::network("https://example.com")),
        Verdict::Denied
    );
    // And the parent's deny is what decides, not the agent's allow: rules are
    // first-match-wins, so the inherited deny has to be in front of it.
    assert_eq!(bounded[0].decision, Decision::Deny);
    assert_eq!(bounded[0].kind, Action::network("x").kind);
}

#[test]
fn a_restricted_parent_does_not_lend_its_allows_to_the_agent() {
    // The parent may write; the agent the model picked may not. Re-applying the
    // parent's allows would give a read-only explorer a writer's permissions,
    // which is the failure mode this rule exists to prevent in the other case.
    let parent = vec![Rule::allow_write("src/**"), Rule::deny_network("**")];
    let agent = vec![Rule::deny_write("*"), Rule::allow_read("**")];
    let bounded = bounded_rules(&parent, &agent, "/repo");

    assert_eq!(
        allows(&bounded, &Action::write_file("src/main.rs")),
        Verdict::Denied
    );
    assert_eq!(
        allows(&bounded, &Action::read_file("README.md")),
        Verdict::Allowed
    );
}

#[test]
fn a_restricted_parent_and_a_rule_less_agent_do_not_open_the_child() {
    // An empty rule list means *unrestricted* to `chat::run_turn`. Falling
    // through to it here would silently give the child everything.
    let parent = vec![Rule::allow_read("src/**"), Rule::deny_network("**")];
    let bounded = bounded_rules(&parent, &[], "/repo");
    assert_eq!(bounded, parent);
    assert_eq!(
        allows(&bounded, &Action::network("https://example.com")),
        Verdict::Denied
    );
}

#[test]
fn the_parents_denies_come_first_so_they_win() {
    // Rules are first-match-wins, so order is the whole mechanism.
    let parent = vec![Rule::deny_read("secret/**")];
    let agent = vec![Rule::allow_read("**")];
    let bounded = bounded_rules(&parent, &agent, "/repo");

    assert_eq!(bounded[0].decision, Decision::Deny);
    // `secret/key` is denied despite the agent's blanket allow that follows.
    assert_eq!(
        allows(&bounded, &Action::read_file("secret/key")),
        Verdict::Denied
    );
    assert_eq!(
        allows(&bounded, &Action::read_file("src/lib.rs")),
        Verdict::Allowed
    );
}

#[test]
fn ask_rules_are_not_copied_from_the_parent() {
    // A child cannot answer an `ask` (nobody is watching), so carrying an ask over
    // would only produce a denial with a confusing reason; the agent's own list is
    // what bounds it. Only denies are inherited.
    let parent = vec![Rule::ask_write("**"), Rule::deny_network("**")];
    let agent = vec![Rule::allow_write("src/**")];
    let bounded = bounded_rules(&parent, &agent, "/repo");

    assert!(
        bounded.iter().all(|rule| rule.decision != Decision::Ask),
        "{bounded:?}"
    );
    assert_eq!(
        allows(&bounded, &Action::write_file("src/main.rs")),
        Verdict::Allowed
    );
}

#[test]
fn the_parents_absolute_scope_survives_into_the_child() {
    // The default profile grants the launch directory and /tmp absolutely with a
    // deny/allow pair. Only the deny is inherited, so the child used to refuse
    // the absolute spelling of a path it could already reach through `bash`.
    let parent = permissions::default_session_rules("/work/repo");
    let agent = vec![Rule::allow_read("src/**"), Rule::allow_write("src/**")];
    let bounded = bounded_rules(&parent, &agent, "/work/repo");

    assert_eq!(
        allows(&bounded, &Action::write_file("src/main.rs")),
        Verdict::Allowed,
        "relative writes still follow the agent"
    );
    assert_eq!(
        allows(&bounded, &Action::write_file("/work/repo/src/main.rs")),
        Verdict::Allowed,
        "the absolute spelling of the same file must not be blocked"
    );
    assert_eq!(
        allows(&bounded, &Action::write_file("/tmp/scratch.txt")),
        Verdict::Allowed
    );

    // Outside the parent's grant stays denied.
    assert_eq!(
        allows(&bounded, &Action::write_file("/etc/passwd")),
        Verdict::Denied
    );
    assert_eq!(
        allows(&bounded, &Action::read_file("/work/repo/../secret")),
        Verdict::Denied
    );
}

#[test]
fn a_parent_that_denies_absolute_paths_does_not_lend_the_scope() {
    // The old profile's `deny_read("/**")` really meant "no absolute paths".
    // Re-adding the cwd scope for it would widen the child, so the probe must
    // only carry a scope the parent itself permits.
    let parent = vec![
        Rule::deny_read("/**"),
        Rule::allow_read("**"),
        Rule::deny_write("/**"),
        Rule::allow_write("**"),
    ];
    let agent = vec![Rule::allow_write("**")];
    let bounded = bounded_rules(&parent, &agent, "/work/repo");

    assert_eq!(
        allows(&bounded, &Action::write_file("/work/repo/x")),
        Verdict::Denied
    );
    assert_eq!(
        allows(&bounded, &Action::write_file("/tmp/x")),
        Verdict::Denied
    );
    // Relative paths still follow the agent.
    assert_eq!(
        allows(&bounded, &Action::write_file("src/main.rs")),
        Verdict::Allowed
    );
}
#[test]
fn a_restricted_child_can_read_its_own_project_relatively() {
    // The bug: the default profile grants the launch directory with the
    // absolute pair `deny_read("/**")` + `allow_read("/abs/**")`. Only the deny
    // is inherited, and glob matching is textual, so a *relative* path matched
    // nothing and fell through to deny-by-default. An explorer child then could
    // not read `doc/subagents.md` and had to be told absolute paths.
    let parent = permissions::default_session_rules("/work/repo");
    // A realistic read-only explorer: the tool axis is opened, but it carries no
    // path rules of its own, so every *target* decision comes from the
    // inherited scope. This is the shape that reproduced "it has to use an
    // absolute path".
    let agent = vec![Rule::allow_tool("read_file"), Rule::allow_tool("list_dir")];
    let bounded = bounded_rules(&parent, &agent, "/work/repo");

    for path in [
        "doc/subagents.md",
        "src/main.rs",
        "./src/main.rs",
        "README.md",
        "crates/chat/src/turn.rs",
    ] {
        assert_eq!(
            allows(&bounded, &Action::read_file(path)),
            Verdict::Allowed,
            "a child sharing the parent's cwd must read {path:?} the way the parent can"
        );
    }

    // The narrowed scopes still bound it: traversal and siblings stay denied.
    assert_eq!(
        allows(&bounded, &Action::read_file("../elsewhere/x")),
        Verdict::Denied
    );
    assert_eq!(
        allows(&bounded, &Action::read_file("/etc/passwd")),
        Verdict::Denied
    );
    assert_eq!(
        allows(&bounded, &Action::read_file("/work/repo/../secret")),
        Verdict::Denied
    );
}

#[test]
fn the_absolute_scope_does_not_let_a_relative_spelling_escape() {
    // Re-adding a relative `**` allow must not become a way to name a path the
    // absolute rules deny: `../` is denied before either scope is reached.
    let parent = permissions::default_session_rules("/work/repo");
    let agent = vec![Rule::allow_read("**")];
    let bounded = bounded_rules(&parent, &agent, "/work/repo");

    for path in ["../x", "a/../../x", "./../x", ".."] {
        assert_eq!(
            allows(&bounded, &Action::read_file(path)),
            Verdict::Denied,
            "{path:?} must stay denied"
        );
    }
}

#[test]
fn a_web_agent_gets_network_only_when_the_parent_permits_it() {
    // The default profile now allows web_fetch/web_search for the leader, so a
    // scouter or scraper child can be useful. The agent must still carry its own
    // allow_network rule: allows are not inherited, only denies are.
    let parent = permissions::default_session_rules("/repo");
    let agent = vec![
        Rule::allow_tool("web_fetch"),
        Rule::allow_tool("web_search"),
        Rule::allow_network("**"),
    ];
    let bounded = bounded_rules(&parent, &agent, "/repo");
    assert_eq!(
        allows(&bounded, &Action::tool("web_fetch")),
        Verdict::Allowed
    );
    assert_eq!(
        allows(&bounded, &Action::network("https://example.com")),
        Verdict::Allowed
    );

    // A leader that really denies the network keeps the child offline, even
    // when the named agent asks for it.
    let locked_parent = vec![
        Rule::deny_tool("web_fetch"),
        Rule::deny_tool("web_search"),
        Rule::deny_network("**"),
    ];
    let bounded = bounded_rules(&locked_parent, &agent, "/repo");
    assert_eq!(
        allows(&bounded, &Action::tool("web_fetch")),
        Verdict::Denied
    );
    assert_eq!(
        allows(&bounded, &Action::network("https://example.com")),
        Verdict::Denied
    );
}
