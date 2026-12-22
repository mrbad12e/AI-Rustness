//! Activating the `swarm-god` persona must make it the session's main agent,
//! not a delegated child: that is what keeps `subagent` available so it can
//! spawn explorers and builders.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use agents::{Agent, AgentStore};
use app::config::AgentsConfig;
use chat::{PromptParts, SessionOptions, initial_history};
use permissions::Rule;
use store::{NewSession, Store};

/// `HOME` is process-wide, so tests that point the agent store at a scratch home
/// must not overlap.
static HOME_LOCK: Mutex<()> = Mutex::new(());

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "harness-agent-activation-{}-{}-{}",
            tag,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct HomeGuard {
    previous: Option<std::ffi::OsString>,
}

impl HomeGuard {
    fn set(home: &Path) -> Self {
        let previous = std::env::var_os("HOME");
        // SAFETY: HOME_LOCK serializes every test that changes HOME, and the
        // guard restores it before returning.
        unsafe { std::env::set_var("HOME", home) };
        Self { previous }
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(previous) => unsafe { std::env::set_var("HOME", previous) },
            None => unsafe { std::env::remove_var("HOME") },
        }
    }
}

fn swarm_god_rules() -> Vec<Rule> {
    // The installed swarm-god snapshot: relative project reads behind a blanket
    // absolute-path deny, plus the orchestrator's tool permissions.
    vec![
        Rule::deny_read("/**"),
        Rule::allow_read("**"),
        Rule::allow_tool("subagent"),
        Rule::allow_tool("read_file"),
        Rule::allow_tool("list_dir"),
        Rule::allow_tool("grep"),
        Rule::ask_tool("write_file"),
    ]
}

fn explorer_rules() -> Vec<Rule> {
    vec![
        Rule::allow_tool("read_file"),
        Rule::allow_tool("grep"),
        Rule::allow_tool("list_dir"),
        Rule::allow_read("**"),
    ]
}

#[test]
fn activating_swarm_god_keeps_the_main_session_and_subagent_tool() {
    let _lock = HOME_LOCK.lock().unwrap();
    let home = Scratch::new("home");
    let _home = HomeGuard::set(&home);

    let prompt = "You are swarm-god. Delegate first.";
    let mut agent = Agent::new("swarm-god", prompt, "Orchestrator").unwrap();
    agent.permissions = swarm_god_rules();
    AgentStore::open().unwrap().save(&agent).unwrap();

    let project = home.join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let mut store = Store::open(home.join("harness.db")).unwrap();
    let options = SessionOptions::default();
    let mut session = store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost",
            model: "test-model",
            dialect: "openai",
            cwd: project.to_str().unwrap(),
            system_prompt: "old prompt",
            options_json: &options.to_json(),
            permissions: &permissions::default_session_rules(project.to_str().unwrap()),
            ..NewSession::default()
        })
        .unwrap();
    let parts = PromptParts {
        launch_dir: project.to_str().unwrap(),
        global_instructions: "",
        memory: "",
        handoff: "",
    };
    let mut history = initial_history(&session, &parts);
    let mut next_seq = 1;
    let mut api_key = "key".to_string();
    let cfg = AgentsConfig::new();
    let mut observer = chat::PrintObserver::default();

    let activated = super::activate_agent(
        app::mentions::SWARM_GOD_AGENT,
        &mut session,
        &mut history,
        &mut next_seq,
        &mut api_key,
        &options,
        &cfg,
        &mut store,
        &mut observer,
    )
    .unwrap();

    assert!(activated, "the installed persona should activate");
    assert_eq!(session.system_prompt, prompt);
    assert!(
        session.parent_id.is_empty(),
        "the orchestrator must stay the root session, not a child"
    );
    let system = history.first().expect("system prompt present");
    assert!(system.is_system());
    assert!(
        system
            .content
            .as_deref()
            .unwrap_or_default()
            .contains(prompt),
        "the live history must carry the activated persona"
    );
    let policy = permissions::Policy::new().with_rules(session.permissions.clone());
    assert_eq!(
        policy
            .allows(&permissions::Action::tool("subagent"))
            .unwrap(),
        permissions::Verdict::Allowed,
        "the main orchestrator keeps the delegation tool"
    );
    assert_eq!(
        policy
            .allows(&permissions::Action::read_file(
                project.join("src/main.rs").to_string_lossy()
            ))
            .unwrap(),
        permissions::Verdict::Allowed,
        "the orchestrator must be able to verify the project files it delegates"
    );
    assert_eq!(
        policy
            .allows(&permissions::Action::read_file("/etc/passwd"))
            .unwrap(),
        permissions::Verdict::Denied,
        "the workspace scope must not reopen absolute paths outside the project"
    );

    // Delegation hangs off the orchestrator's session rules: an explorer child
    // must keep the project read grant even though the persona only spells it
    // relatively.
    let child_rules = permissions::bounded_rules(
        &session.permissions,
        &explorer_rules(),
        session.cwd.as_str(),
    );
    let child = permissions::Policy::new().with_rules(child_rules);
    assert_eq!(
        child
            .allows(&permissions::Action::read_file(
                project.join("Cargo.toml").to_string_lossy()
            ))
            .unwrap(),
        permissions::Verdict::Allowed,
        "an explorer child needs to read the project the orchestrator could read"
    );
}

#[test]
fn activating_an_agent_repairs_a_session_whose_snapshot_denied_its_workspace() {
    let _lock = HOME_LOCK.lock().unwrap();
    let home = Scratch::new("home");
    let _home = HomeGuard::set(&home);

    let mut agent = Agent::new("swarm-god", "Delegate.", "Orchestrator").unwrap();
    agent.permissions = swarm_god_rules();
    AgentStore::open().unwrap().save(&agent).unwrap();

    let project = home.join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let mut store = Store::open(home.join("harness.db")).unwrap();
    let options = SessionOptions::default();
    // Exactly what the previous activation path persisted: the agent snapshot
    // has no absolute cwd allow, so resolving "Cargo.toml" hits the blanket deny.
    let broken = swarm_god_rules();
    let mut session = store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost",
            model: "test-model",
            dialect: "openai",
            cwd: project.to_str().unwrap(),
            system_prompt: "old prompt",
            options_json: &options.to_json(),
            permissions: &broken,
            ..NewSession::default()
        })
        .unwrap();
    let parts = PromptParts {
        launch_dir: project.to_str().unwrap(),
        global_instructions: "",
        memory: "",
        handoff: "",
    };
    let mut history = initial_history(&session, &parts);
    let mut next_seq = 1;
    let mut api_key = "key".to_string();
    let cfg = AgentsConfig::new();
    let mut observer = chat::PrintObserver::default();

    assert!(
        super::activate_agent(
            app::mentions::SWARM_GOD_AGENT,
            &mut session,
            &mut history,
            &mut next_seq,
            &mut api_key,
            &options,
            &cfg,
            &mut store,
            &mut observer,
        )
        .unwrap()
    );

    let policy = permissions::Policy::new().with_rules(session.permissions.clone());
    assert_eq!(
        policy
            .allows(&permissions::Action::read_file(
                project.join("Cargo.toml").to_string_lossy()
            ))
            .unwrap(),
        permissions::Verdict::Allowed,
        "re-activating the persona must restore the launch-directory grant"
    );
}
