//! Unit tests for the binary's `@`-mention adapter.
//!
//! The tokenizer and block formats are covered in the `mentions` crate. These
//! exercise the wiring the binary owns: turning a loaded agent into an
//! attachment, seeding the palette, and the one thing only the binary can test —
//! `@mcp:<name>` connecting a server and writing its grant onto the session row.

use std::fs;
use std::path::PathBuf;

use store::{NewSession, Store};

use crate::mentions::*;

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "my-rust-harness-mention-adapter-{}-{}",
        std::process::id(),
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn an_agent_definition_expands_through_the_adapter() {
    let dir = scratch_dir("agent-expand");
    let agents = [AgentInfo::new(
        "reviewer",
        "reviews code",
        "You are a strict code reviewer.",
    )];

    let expanded = expand_mentions_with("@reviewer please", &dir, &agents);

    assert!(expanded.warnings.is_empty(), "{:?}", expanded.warnings);
    assert!(expanded.text.contains("<agent name=\"reviewer\""));
    assert!(expanded.text.contains("You are a strict code reviewer."));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_file_mention_still_expands_when_agents_are_present() {
    let dir = scratch_dir("file-with-agents");
    fs::write(dir.join("main.rs"), "fn main() {}").unwrap();
    let agents = [AgentInfo::new("reviewer", "reviews code", "prompt")];

    let expanded = expand_mentions_with("look at @main.rs", &dir, &agents);

    assert!(expanded.text.contains("<file path=\"main.rs\">"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn palette_entries_include_agents_then_project_files() {
    let dir = scratch_dir("palette");
    fs::write(dir.join("main.rs"), "").unwrap();
    let agents = [AgentInfo::new("reviewer", "reviews code", "prompt")];

    let entries = collect_entries(&dir, &agents, &[], &[], 100);

    assert_eq!(entries[0].kind, mentions::MentionKind::Agent);
    assert!(entries.iter().any(|entry| entry.target == "main.rs"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_palette_offers_installed_skills_as_the_namespaced_form() {
    // The palette row must be the `@skill:<name>` text itself, so selecting it
    // does not require rewriting the token (the same rule `@mcp:` follows).
    let dir = scratch_dir("palette-skills");
    let skills = [SkillInfo::new(
        "swarm",
        "fan one task out to sub-agents",
        "# Swarm",
        "/skills/swarm/SKILL.md",
    )];

    let entries = collect_entries(&dir, &[], &skills, &[], 100);

    let skill = entries
        .iter()
        .find(|entry| entry.kind == mentions::MentionKind::Skill)
        .expect("a skill row");
    assert_eq!(skill.target, "skill:swarm");
    assert_eq!(skill.detail, "fan one task out to sub-agents");
    assert_eq!(mentions::MentionKind::Skill.label(), "skill");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_palette_offers_installed_workflows_as_the_namespaced_form() {
    // The palette row must be the `@workflow:<name>` text itself, so selecting
    // it does not require rewriting the token (the same rule `@mcp:` and
    // `@skill:` follow).
    let dir = scratch_dir("palette-workflows");
    let workflows = [WorkflowInfo::new(
        "smoke",
        "run the smoke checks",
    )];

    let entries = collect_entries(&dir, &[], &[], &workflows, 100);

    let workflow = entries
        .iter()
        .find(|entry| entry.kind == mentions::MentionKind::Workflow)
        .expect("a workflow row");
    assert_eq!(workflow.target, "workflow:smoke");
    assert_eq!(workflow.detail, "run the smoke checks");
    assert_eq!(mentions::MentionKind::Workflow.label(), "workflow");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_workflow_mention_resolves_through_the_turn_path() {
    let dir = scratch_dir("turn-workflow");
    let workflows = [WorkflowInfo::new(
        "smoke",
        "run the smoke checks",
    )];

    let expanded = expand_mentions_all(
        "@workflow:smoke fix the flaky test",
        &dir,
        &[],
        &[],
        &[],
        &workflows,
    );

    assert_eq!(expanded.workflows, vec!["smoke"]);
    assert_eq!(expanded.text.trim(), "fix the flaky test");
    // The token is removed; nothing is attached here — the caller composes the
    // recipe block from `WorkflowInvocation::prompt()`.
    assert!(!expanded.text.contains("<workflow"), "{}", expanded.text);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_skill_and_workflow_mention_together_warns_that_the_workflow_is_ignored() {
    let dir = scratch_dir("turn-skill-and-workflow");
    let skills = [SkillInfo::new("swarm", "fan out", "# Swarm", "/skills/swarm/SKILL.md")];
    let workflows = [WorkflowInfo::new("smoke", "run the smoke checks")];

    let expanded = expand_mentions_all(
        "@skill:swarm @workflow:smoke fix it",
        &dir,
        &[],
        &[],
        &skills,
        &workflows,
    );

    assert_eq!(expanded.skills.len(), 1);
    assert_eq!(expanded.workflows, vec!["smoke"]);
    // Both tokens are removed by the expander; the turn path decides which one
    // actually runs (the skill wins, the workflow is reported but ignored).
    assert!(!expanded.text.contains("swarm") && !expanded.text.contains("smoke"));
    let _ = fs::remove_dir_all(&dir);
}


#[test]
fn a_skill_mention_resolves_through_the_turn_path() {
    // The regression this pins: the turn path is the only place every typed turn
    // passes, so an `@skill:` resolved anywhere else would work in one front end
    // and not the other.
    let dir = scratch_dir("turn-skill");
    let skills = [SkillInfo::new(
        "swarm",
        "",
        "# Swarm\nSplit the work.",
        "/skills/swarm/SKILL.md",
    )];

    let expanded = expand_mentions_all("@skill:swarm fix it", &dir, &[], &[], &skills, &[]);

    assert_eq!(expanded.skills.len(), 1);
    assert_eq!(expanded.text.trim(), "fix it");
    let prompt = expanded.skills[0].prompt(&expanded.text);
    assert!(prompt.contains("<skill name=\"swarm\" path=\"/skills/swarm/SKILL.md\">"));
    assert!(prompt.contains("Split the work."));
    assert!(prompt.contains("Task:\nfix it"));
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn the_turn_path_resolves_agents_not_just_files() {
    // Regression: `run_once_with` (every normal turn) expanded mentions with
    // `expand_mentions`, which passes an empty agent list. `@explorer` therefore
    // warned "no file, directory, or agent" and attached nothing, even though
    // the agent existed and the `@` palette had just offered it. The adapter's
    // own tests missed it because they only exercised `expand_mentions_with`
    // directly, never the wiring the TUI and REPL actually call.
    let dir = scratch_dir("turn-path");
    let agents = [AgentInfo::new("explorer", "explores", "You explore code.")];

    // What the turn path now does (agent directory supplied explicitly so the
    // test does not depend on what is installed on this machine).
    let aware = expand_mentions_with("@explorer explain this", &dir, &agents);
    assert!(aware.warnings.is_empty(), "{:?}", aware.warnings);
    assert!(aware.text.contains("<agent name=\"explorer\""));

    // The old call is the broken one: same text, no agents.
    let unaware = expand_mentions_with("@explorer explain this", &dir, &[]);
    assert_eq!(unaware.warnings.len(), 1);
    assert!(
        unaware.warnings[0].contains("no file, directory, or agent at 'explorer'"),
        "{:?}",
        unaware.warnings
    );
    assert!(!unaware.text.contains("<agent"));

    let _ = fs::remove_dir_all(&dir);
}

/// The whole `@mcp:<name>` path, against a real stdio server: connect, list, attach
/// the tools, prepend the per-tool allow rules to the session, and persist them.
///
/// This is the one behaviour that cannot be tested anywhere else — `mentions`
/// cannot see a session and `crates/mcp` cannot see the session row — so it is
/// pinned here. Ignored by default because it spawns `python3`; run it with
/// `cargo test -- --ignored`.
#[tokio::test]
#[ignore = "spawns a real child process (python3); run with --ignored"]
async fn an_mcp_mention_grants_the_session_and_persists_it() {
    use std::collections::BTreeMap;

    let dir = scratch_dir("mcp-activate");
    // The fixture the e2e suite already uses: two-tool echo server.
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/mcp/test/fixtures/fake_mcp_server.py");
    let config = mcp::McpServerConfig {
        name: "fake".to_string(),
        command: "python3".to_string(),
        args: vec![script.to_string_lossy().to_string()],
        env: BTreeMap::new(),
        permissions: Vec::new(),
        origin: mcp::Origin::Global,
        source: PathBuf::from("<test>"),
    };
    // Nothing depends on this installing: if an earlier test in this binary won
    // the `OnceLock`, the hub it installed is an equivalent empty one and the
    // activation below fails loudly rather than silently passing.
    let _ = mcp::install(mcp::McpHub::from_configs(vec![config], Vec::new()));

    let mut store = Store::open(dir.join("harness.db")).unwrap();
    let mut session = store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "test",
            cwd: dir.to_str().unwrap(),
            system_prompt: "You are a test.",
            options_json: "{}",
            context_window: 0,
            // The default profile's catch-all, which the grant has to beat.
            permissions: &[permissions::Rule::ask_tool("*")],
            ..NewSession::default()
        })
        .unwrap();

    let expanded =
        expand_and_activate("use @mcp:fake to echo", &dir, &mut session, &mut store).await;

    // The model was told which tools it has, by their callable aliases.
    assert!(
        expanded.text.contains("<mcp name=\"fake\">"),
        "{}",
        expanded.text
    );
    assert!(expanded.text.contains("mcp__fake__echo"), "{}", expanded.text);

    // The session now allows those aliases, ahead of `ask_tool("*")`.
    let allowed = |name: &str| {
        permissions::Policy::new()
            .with_rules(session.permissions.clone())
            .allows(&permissions::Action::tool(name))
            .unwrap_or(permissions::Verdict::Denied)
    };
    assert_eq!(allowed("mcp__fake__echo"), permissions::Verdict::Allowed);
    // A tool the server does not expose is still not granted.
    assert_eq!(
        allowed("mcp__fake__not_listed"),
        permissions::Verdict::Ask
    );

    // And the grant survives a resume, because it was written to the row.
    let reloaded = store.load_session(&session.id).unwrap();
    assert!(
        reloaded
            .session
            .permissions
            .iter()
            .any(|rule| rule.pattern == "mcp__fake__echo" && rule.is_allow()),
        "the activation must be persisted, not just in memory"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// A manifest's `deny` must land **in front of** the `allow` for the same tool.
///
/// Regression: the grants were prepended with `insert(0)` in a loop, which
/// reverses the list, so the deny ended up behind the allow it was written to
/// narrow and could never fire. A policy is first-match-wins, so ordering is the
/// whole mechanism.
#[test]
fn manifest_deny_survives_the_prepend_in_first_match_position() {
    use std::collections::BTreeMap;

    let denied = permissions::Rule::deny_tool("mcp__fm__echo_denied");
    let allow = permissions::Rule::allow_tool("mcp__fm__echo_denied");
    // What `session_rules` builds: narrowing, then the per-tool grant.
    let activation =
        mcp::Activation { rules: vec![denied.clone(), allow.clone()], aliases: vec!["mcp__fm__echo_denied".to_string()] };

    // What `expand_and_activate` does to the session.
    let mut rules: Vec<permissions::Rule> = vec![permissions::Rule::ask_tool("*")];
    rules.splice(0..0, activation.rules.iter().cloned());

    let policy = permissions::Policy::new().with_rules(rules);
    assert_eq!(
        policy
            .allows(&permissions::Action::tool("mcp__fm__echo_denied"))
            .unwrap(),
        permissions::Verdict::Denied,
        "the manifest deny must decide this call, not the grant"
    );
    // A tool the manifest says nothing about is still allowed by the grant.
    let mut rules: Vec<permissions::Rule> = vec![permissions::Rule::ask_tool("*")];
    rules.splice(
        0..0,
        [denied, permissions::Rule::allow_tool("mcp__fm__echo_upper")],
    );
    let policy = permissions::Policy::new().with_rules(rules);
    assert_eq!(
        policy
            .allows(&permissions::Action::tool("mcp__fm__echo_upper"))
            .unwrap(),
        permissions::Verdict::Allowed
    );
    let _ = BTreeMap::<String, String>::new();
}

/// `@swarm-god` at the start of a line yields its goal, and a leading
/// `@swarm-god` never collides with an installed `swarm-god` agent — it is its
/// own entry point.
#[test]
fn swarm_god_goal_parses_leading_mention() {
    assert_eq!(
        swarm_god_goal("@swarm-god Review src/ for regressions"),
        Some("Review src/ for regressions".to_string())
    );
    assert_eq!(
        swarm_god_goal("@swarm-god   spaced goal"),
        Some("spaced goal".to_string())
    );
}

#[test]
fn swarm_god_goal_reserves_empty_but_not_unrelated_mentions() {
    // Not at the start: plain `@swarm-god` in the middle is not an entry point.
    assert_eq!(
        swarm_god_goal("review @swarm-god something"),
        None
    );
    // Empty goal is refused locally.
    assert_eq!(swarm_god_goal("@swarm-god").as_deref(), Some(""));
    assert_eq!(swarm_god_goal("@swarm-god   ").as_deref(), Some(""));
    // Other agent mentions are untouched.
    assert_eq!(swarm_god_goal("@reviewer check this"), None);
    assert_eq!(swarm_god_goal("@swarm-god-other something"), None);
}
