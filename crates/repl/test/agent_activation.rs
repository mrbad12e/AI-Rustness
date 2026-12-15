//! Activating the `swarm-god` persona must make it the session's main agent,
//! not a delegated child: that is what keeps `subagent` available so it can
//! spawn explorers and builders.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use agents::{Agent, AgentStore};
use app::config::AgentsConfig;
use chat::{PromptParts, SessionOptions, initial_history};
use permissions::Rule;
use store::{NewSession, Store};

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
        // SAFETY: this is the only test in this crate that changes HOME, and the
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

#[test]
fn activating_swarm_god_keeps_the_main_session_and_subagent_tool() {
    let home = Scratch::new("home");
    let _home = HomeGuard::set(&home);

    let prompt = "You are swarm-god. Delegate first.";
    let rules = vec![
        Rule::allow_tool("subagent"),
        Rule::allow_tool("read_file"),
        Rule::ask_tool("write_file"),
    ];
    let mut agent = Agent::new("swarm-god", prompt, "Orchestrator").unwrap();
    agent.permissions = rules.clone();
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
            permissions: &[Rule::allow_tool("read_file")],
            ..NewSession::default()
        })
        .unwrap();
    let parts = PromptParts {
        launch_dir: project.to_str().unwrap(),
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
    assert_eq!(session.permissions, rules);
    let system = history.first().expect("system prompt present");
    assert!(system.is_system());
    assert!(
        system.content.as_deref().unwrap_or_default().contains(prompt),
        "the live history must carry the activated persona"
    );
    assert!(
        permissions::Policy::new()
            .with_rules(session.permissions.clone())
            .allows(&permissions::Action::tool("subagent"))
            .unwrap()
            == permissions::Verdict::Allowed,
        "the main orchestrator keeps the delegation tool"
    );
}
