//! What an attempt's session rules and offered tools are.
//!
//! The measured failure these cover: a read-only worker with no named agent was
//! given only `scope::compile`'s rules, so `list_dir(root)`, every relative path and
//! every `bash` command were refused while the ledger called the run completed. The
//! compiled rules now carry the default profile's read shape and shell command list,
//! so the agentless path works on its own; the named-agent path replaces that read
//! surface with the profile the user installed, and the capability still decides
//! which tools are offered.

use std::path::Path;

use permissions::{Action, ActionKind, Policy, Rule, Verdict};

use crate::worker::{attempt_policy, worker_tool_names};
use crate::{Capability, compile_scope};

fn root() -> &'static str {
    "/repo"
}

fn compiled(capability: Capability) -> Vec<Rule> {
    compile_scope(capability, &[], Path::new(root()))
        .expect("the scopes are valid")
        .rules()
}

/// The orchestrator's tool rules, as the default profile writes them: the built-ins
/// are allowed and anything unlisted asks (which a `DenyApprover` worker turns into a
/// refusal, so it is not offered).
fn parent() -> Policy {
    Policy::new().with_rules(vec![
        Rule::allow_tool("read_file"),
        Rule::allow_tool("read_lines"),
        Rule::allow_tool("list_dir"),
        Rule::allow_tool("find_files"),
        Rule::allow_tool("grep"),
        Rule::allow_tool("bash"),
        Rule::ask_tool("*"),
    ])
}

/// The policy `code-reviewer.json` describes, as `bounded_rules` would hand it over:
/// the parent's denies first (none here), then the profile's own rules.
fn reviewer() -> Vec<Rule> {
    vec![
        Rule::allow_read("**"),
        Rule::allow_tool("read_file"),
        Rule::allow_tool("read_lines"),
        Rule::allow_tool("list_dir"),
        Rule::allow_tool("find_files"),
        Rule::allow_tool("grep"),
        Rule::allow_tool("bash"),
        Rule::deny_tool("write_file"),
        Rule::deny_tool("str_replace"),
        Rule::deny_command("sed"),
        Rule::allow_command("git"),
        Rule::allow_command("cargo"),
    ]
}

fn available() -> Vec<String> {
    worker_tool_names()
}

#[test]
fn without_an_agent_the_capability_rules_read_and_run_basic_commands() {
    let parent = parent();
    let (rules, offered) = attempt_policy(
        Capability::RepoReadonly,
        compiled(Capability::RepoReadonly),
        &[],
        &parent,
        &available(),
    );
    // The compiled rules now carry the default profile's read shape and shell
    // command list, so an unnamed task is no longer blocked by the three denials
    // the measured run hit.
    let policy = Policy::new().with_rules(rules);
    assert_eq!(
        policy
            .allows(&Action::read_file(format!("{}/src/main.rs", root())))
            .unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy.allows(&Action::read_file("src/main.rs")).unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy.allows(&Action::read_file(root())).unwrap(),
        Verdict::Allowed
    );
    // The compiled shell list is the default profile's, and version control is no
    // longer on it — so an unattended worker cannot run `git` at all.
    assert_eq!(
        policy.allows_bash("git status").unwrap().verdict,
        Verdict::Ask
    );
    assert_eq!(
        policy.allows_bash("echo hi").unwrap().verdict,
        Verdict::Allowed
    );
    // The relative twin sits behind the blanket deny, so it cannot reach outside
    // the project.
    assert_eq!(
        policy.allows(&Action::read_file("/etc/passwd")).unwrap(),
        Verdict::Denied
    );
    // A language runtime still asks, which an unattended worker cannot approve.
    assert_eq!(
        policy.allows_bash("cargo test").unwrap().verdict,
        Verdict::Ask
    );
    assert_eq!(
        policy
            .allows_bash("sed -i s/x/y/ src/main.rs")
            .unwrap()
            .verdict,
        Verdict::Denied
    );
    assert!(offered.contains(&"read_file".to_string()), "{offered:?}");
    assert!(offered.contains(&"bash".to_string()), "{offered:?}");
    // The orchestrator only *asks* about `mailbox_send`; a worker has no approver, and
    // the capability names it as the report channel, so it is offered and allowed.
    assert!(offered.contains(&"mailbox_send".to_string()), "{offered:?}");
    assert_eq!(
        policy.allows(&Action::tool("mailbox_send")).unwrap(),
        Verdict::Allowed
    );
}

#[test]
fn a_named_agent_can_read_relatively_list_the_root_and_allow_git_itself() {
    let parent = parent();
    let (rules, offered) = attempt_policy(
        Capability::RepoReadonly,
        compiled(Capability::RepoReadonly),
        &reviewer(),
        &parent,
        &available(),
    );
    let policy = Policy::new().with_rules(rules);

    // The three denials that made the measured run report "blocked".
    assert_eq!(
        policy.allows(&Action::read_file("src/main.rs")).unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy.allows(&Action::read_file(root())).unwrap(),
        Verdict::Allowed
    );
    // `git` is no longer in the default profile, so it works here only because the
    // named profile allowlists it — the case a persona file exists for.
    assert_eq!(
        policy.allows_bash("git diff -- src").unwrap().verdict,
        Verdict::Allowed
    );
    // The capability still bounds the offer, and the profile's denies still decide.
    assert!(offered.contains(&"bash".to_string()), "{offered:?}");
    assert_eq!(
        policy.allows(&Action::tool("write_file")).unwrap(),
        Verdict::Denied
    );
    assert_eq!(
        policy.allows(&Action::tool("str_replace")).unwrap(),
        Verdict::Denied
    );
    assert_eq!(
        policy
            .allows_bash("sed -i s/x/y/ src/main.rs")
            .unwrap()
            .verdict,
        Verdict::Denied
    );
    // A tool the profile never names does not inherit the policy's allow default.
    assert_eq!(
        policy.allows(&Action::tool("subagent")).unwrap(),
        Verdict::Denied
    );
    // The run channel is re-added behind the profile: `code-reviewer.json` does not
    // mention `mailbox_send`, and a worker that cannot report has no channel back.
    assert!(offered.contains(&"mailbox_send".to_string()), "{offered:?}");
    assert_eq!(
        policy.allows(&Action::tool("mailbox_send")).unwrap(),
        Verdict::Allowed
    );
}

#[test]
fn a_parent_or_profile_deny_still_removes_the_run_channel() {
    // The parent's rules are first-match-wins, so a specific deny precedes the
    // profile's `ask_tool("*")` catch-all — the order `default_session_rules` uses.
    let denied_parent = Policy::new()
        .with_rule(Rule::deny_tool("mailbox_send"))
        .with_rule(Rule::ask_tool("*"));
    let (_, offered) = attempt_policy(
        Capability::RepoReadonly,
        compiled(Capability::RepoReadonly),
        &[],
        &denied_parent,
        &available(),
    );
    assert!(
        !offered.contains(&"mailbox_send".to_string()),
        "{offered:?}"
    );

    // A profile that explicitly denies it wins over the re-added allow.
    let mut agent = reviewer();
    agent.push(Rule::deny_tool("mailbox_send"));
    let (rules, offered) = attempt_policy(
        Capability::RepoReadonly,
        compiled(Capability::RepoReadonly),
        &agent,
        &parent(),
        &available(),
    );
    assert!(
        !offered.contains(&"mailbox_send".to_string()),
        "{offered:?}"
    );
    let policy = Policy::new().with_rules(rules);
    assert_eq!(
        policy.allows(&Action::tool("mailbox_send")).unwrap(),
        Verdict::Denied
    );
}

#[test]
fn an_agent_that_denies_a_tool_takes_it_out_of_the_offer() {
    let mut agent = reviewer();
    agent.retain(|rule| !(rule.kind == ActionKind::Tool && rule.pattern == "bash"));
    agent.push(Rule::deny_tool("bash"));
    let (_, offered) = attempt_policy(
        Capability::RepoReadonly,
        compiled(Capability::RepoReadonly),
        &agent,
        &parent(),
        &available(),
    );
    assert!(!offered.contains(&"bash".to_string()), "{offered:?}");
    assert!(offered.contains(&"read_file".to_string()), "{offered:?}");
}

#[test]
fn a_write_or_no_tool_capability_ignores_the_profile() {
    for capability in [Capability::RepoWrite, Capability::NoTools] {
        let scopes: Vec<String> = if capability.writes() {
            vec!["src/**".to_string()]
        } else {
            Vec::new()
        };
        let compiled = compile_scope(capability, &scopes, Path::new(root()))
            .expect("the scopes are valid")
            .rules();
        let (rules, offered) =
            attempt_policy(capability, compiled, &reviewer(), &parent(), &available());
        // The profile's rules never replace the compiled ones here; only the
        // capability's own tool allows are filtered by the parent.
        assert!(
            !rules
                .iter()
                .any(|rule| rule.kind == ActionKind::ReadFile && rule.pattern == "**"),
            "{capability}: the profile leaked into {rules:?}"
        );
        if capability.writes() {
            assert!(
                rules
                    .iter()
                    .any(|rule| rule.kind == permissions::ActionKind::WriteFile
                        && rule.pattern == "/repo/src/**"),
                "the write scope survives: {rules:?}"
            );
        }
        assert_eq!(
            offered.is_empty(),
            capability == Capability::NoTools,
            "{capability}: {offered:?}"
        );
        let policy = Policy::new().with_rules(rules);
        // The profile's `ReadFile **` must not leak into either capability.
        assert_eq!(
            policy.allows(&Action::read_file("src/main.rs")).unwrap(),
            Verdict::Denied
        );
    }
}
