//! The coordinator against a scripted provider: the one thing the offline tests cannot
//! prove is that `start` drives the ledger correctly end to end.
//!
//! `#[ignore]`d, like `crates/mcp/test/e2e.rs`, because it needs `python3` and a running
//! server: `cargo test` must stay offline. Run it with
//!
//! ```text
//! python3 /mnt/my_drive/killer/projects/fake-model/run_swarm_plan.py
//! ```
//!
//! which starts the fixture, exports `FAKE_MODEL_URL`, and invokes this test with
//! `--ignored`. Each scenario is a goal string the fixture recognises, so one running
//! server serves all three.

use std::path::PathBuf;

use crate::{Candidates, Limits, RunRequest, start};
use chat::CancelToken;
use store::{Store, SwarmStatus};

/// A temp database directory that deletes itself.
///
/// `Store::open_in_memory` is `#[cfg(test)]` inside `store`, so it is not visible from
/// another crate's tests; a file database in a scratch directory is the equivalent.
/// The guard must be bound to a named local — `let db = Scratch::new(..).db()` would
/// drop it at the end of the statement and delete the directory before use.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("swarm-live-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("creating the scratch directory");
        Self(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("harness.db")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Never `unwrap` here: this runs while a failing test unwinds.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn base_url() -> String {
    std::env::var("FAKE_MODEL_URL").unwrap_or_else(|_| "http://127.0.0.1:18765".to_string())
}

/// A store with one orchestrator session, plus the request that uses it.
fn setup(scratch: &Scratch, goal: &str) -> (Store, RunRequest) {
    let mut store = Store::open(scratch.db()).unwrap();
    // The orchestrator's *session row* is what `chat::complete` reads the provider,
    // endpoint, model and dialect from, which is why the caller builds it and the
    // coordinator only receives it: cost and failure attribution follow the row.
    let orchestrator = store
        .create_session(store::NewSession {
            provider: "fake-provider",
            base_url: &base_url(),
            model: "fake-model",
            dialect: "openai",
            cwd: "/tmp/swarm-live",
            system_prompt: "orchestrator",
            options_json: "{}",
            context_window: 128_000,
            permissions: &[],
            parent_id: "",
            agent: "",
        })
        .expect("creating the orchestrator session");
    let request = RunRequest {
        goal: goal.to_string(),
        owner_session_id: "owner-session".to_string(),
        project_root: PathBuf::from("/tmp/swarm-live"),
        limits: Limits::default(),
        candidates: Candidates::new(vec!["fake-provider".to_string()], Vec::new()),
        orchestrator,
        api_key: "fake-key".to_string(),
    };
    (store, request)
}

fn events(store: &Store, run_id: &str) -> Vec<(String, String)> {
    store
        .list_events(run_id, 0, 100)
        .unwrap()
        .into_iter()
        .map(|event| (event.event_type, event.payload_json.to_string()))
        .collect()
}

#[tokio::test]
#[ignore = "needs python3 and the fake model server: run fake-model/run_swarm_plan.py"]
async fn a_goal_is_planned_and_the_plan_lands_in_the_ledger() {
    let scratch = Scratch::new("plan");
    let (mut store, request) = setup(&scratch, "swarm-plan: find the parser call sites");
    let orchestrator_id = request.orchestrator.id.clone();
    let client = reqwest::Client::new();
    let started = start(&client, &mut store, request, &CancelToken::default())
        .await
        .expect("the fixture returns a valid plan");

    assert_eq!(started.rounds, 1, "a good plan costs one round");
    let ids: Vec<&str> = started
        .plan
        .tasks
        .iter()
        .map(|task| task.id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["t1", "t2"],
        "execution order: t1 before its dependant"
    );
    assert_eq!(started.plan.tasks[1].depends_on, vec!["t1".to_string()]);

    // The ledger, in order: created, planning, accepted, stored, active.
    let kinds: Vec<String> = events(&store, &started.id)
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(
        kinds,
        vec![
            "run_created",
            "run_status",
            "plan_accepted",
            "plan_stored",
            "run_status"
        ],
        "{kinds:?}"
    );

    let run = store.get_run(&started.id).unwrap().unwrap();
    assert_eq!(run.status, SwarmStatus::Active);
    assert_eq!(run.owner_session_id, "owner-session");

    // The accepted plan is stored field by field, so an audit can read it without the
    // code that produced it.
    let accepted = events(&store, &started.id)
        .into_iter()
        .find(|(kind, _)| kind == "plan_accepted")
        .map(|(_, payload)| payload)
        .unwrap();
    assert!(
        accepted.contains("\"title\":\"Read the parser\""),
        "{accepted}"
    );
    assert!(
        accepted.contains("\"capability\":\"repo_readonly\""),
        "{accepted}"
    );
    assert!(accepted.contains("\"depends_on\":[\"t1\"]"), "{accepted}");

    // The orchestrator's tokens are attributed to its own session with the swarm kind,
    // which is what keeps `/cost` from merging them into "other" (review question 10).
    let usage = store.usage_report(Some(&orchestrator_id)).unwrap();
    assert_eq!(usage.requests, 1, "one plan request was made");
    assert_eq!(usage.by_kind[0].0, store::RequestKind::Swarm);
}

#[tokio::test]
#[ignore = "needs python3 and the fake model server: run fake-model/run_swarm_plan.py"]
async fn a_refused_plan_is_corrected_in_a_second_round() {
    let scratch = Scratch::new("retry");
    let (mut store, request) = setup(&scratch, "swarm-plan-retry: find the parser call sites");
    let client = reqwest::Client::new();
    let started = start(&client, &mut store, request, &CancelToken::default())
        .await
        .expect("the second proposal is valid");

    assert_eq!(started.rounds, 2, "the first proposal was refused");
    let kinds: Vec<String> = events(&store, &started.id)
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(
        kinds,
        vec![
            "run_created",
            "run_status",
            "plan_refused",
            "plan_accepted",
            "plan_stored",
            "run_status"
        ],
        "{kinds:?}"
    );

    // The refusal names *every* fault, not the first: one correction, one round.
    let refused = events(&store, &started.id)
        .into_iter()
        .find(|(kind, _)| kind == "plan_refused")
        .map(|(_, payload)| payload)
        .unwrap();
    assert!(refused.contains("unknown-agent"), "{refused}");
}

#[tokio::test]
#[ignore = "needs python3 and the fake model server: run fake-model/run_swarm_plan.py"]
async fn a_run_that_never_plans_is_failed_with_the_last_audit() {
    let scratch = Scratch::new("prose");
    let (mut store, request) = setup(&scratch, "swarm-plan-prose: find the parser call sites");
    let client = reqwest::Client::new();
    let error = start(&client, &mut store, request, &CancelToken::default())
        .await
        .expect_err("prose is never a plan");
    let message = format!("{error:#}");
    assert!(
        message.contains("no acceptable plan after 3 attempt(s)"),
        "{message}"
    );
    assert!(message.contains("unreadable-reply"), "{message}");

    // Nothing was left in `planning`: a refused run terminates, which is the edge §4
    // was missing until this slice.
    let run = store
        .latest_run_for_session("owner-session")
        .unwrap()
        .expect("the failed run is still in the ledger");
    assert_eq!(run.status, SwarmStatus::Failed);
}

// --- Live full review over the decisions wire --------------------------------

struct LiveNvidiaHost {
    base_url: String,
    api_key: String,
}

impl crate::WorkerHost for LiveNvidiaHost {
    fn resolve(&self, spec: &crate::WorkerSpec) -> Result<crate::WorkerTarget, String> {
        Ok(crate::WorkerTarget {
            provider: "nvidia".to_string(),
            base_url: self.base_url.clone(),
            model: "nvidia/nemotron-3.5-super-vl-120b-a12b".to_string(),
            dialect: "openai".to_string(),
            api_key: self.api_key.clone(),
            agent: spec.agent.clone(),
            persona: String::new(),
            global_instructions: String::new(),
            permissions: Vec::new(),
        })
    }
}

struct LiveResolver {
    base_url: String,
    api_key: String,
}

impl crate::decision::DecisionEndpointResolver for LiveResolver {
    fn resolve(
        &self,
        selection: &crate::decision::EndpointSelection,
    ) -> anyhow::Result<crate::decision::ResolvedEndpoint> {
        Ok(crate::decision::ResolvedEndpoint {
            session: crate::decision::endpoint::session_for(
                selection,
                &self.base_url,
                "openai",
                "/tmp/swarm-live",
            ),
            api_key: self.api_key.clone(),
        })
    }
}

#[tokio::test]
#[ignore = "needs a saved nvidia credential and network access"]
async fn live_review_plans_with_chat_and_decides_with_decisions_endpoint() {
    let Ok(home) = std::env::var("HOME") else {
        return;
    };
    let path = std::path::Path::new(&home).join(".agents/credential/config.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        eprintln!("skipping live review: no saved credential file");
        return;
    };
    let config: serde_json::Value = serde_json::from_str(&text).expect("credential config is JSON");
    let Some(nvidia) = config.get("nvidia") else {
        eprintln!("skipping live review: no saved nvidia provider");
        return;
    };
    let Some(api_key) = nvidia["key"].as_str().map(str::to_string) else {
        eprintln!("skipping live review: no nvidia key");
        return;
    };
    let Some(base_url) = nvidia["base_url"].as_str().map(str::to_string) else {
        eprintln!("skipping live review: no nvidia base_url");
        return;
    };

    let scratch = Scratch::new("live-review");
    let project = scratch.0.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(
        project.join("src/main.rs"),
        "fn divide(a: i32, b: i32) -> i32 {\n    a / b\n}\n\nfn main() {\n    println!(\"{}\", divide(10, 0));\n}\n",
    )
    .unwrap();
    let project_root = project.to_string_lossy().to_string();

    let mut store = Store::open(scratch.db()).unwrap();
    let root = store
        .create_session(store::NewSession {
            provider: "nvidia",
            base_url: &base_url,
            model: "nvidia/nemotron-3.5-super-vl-120b-a12b",
            dialect: "openai",
            cwd: &project_root,
            system_prompt: "",
            options_json: "{}",
            context_window: 128_000,
            permissions: &[],
            parent_id: "",
            agent: "",
        })
        .expect("creating the root session");

    let _ = crate::set_worker_host(Box::new(LiveNvidiaHost {
        base_url: base_url.clone(),
        api_key: api_key.clone(),
    }));
    let resolver = LiveResolver {
        base_url: base_url.clone(),
        api_key: api_key.clone(),
    };
    let settings = crate::DecisionSettings::default();
    let mut models = std::collections::BTreeMap::new();
    models.insert(
        "nvidia".to_string(),
        vec!["nvidia/nemotron-3.5-super-vl-120b-a12b".to_string()],
    );
    let mut observer = chat::PrintObserver::default();
    let result = crate::review_with_decision(
        &reqwest::Client::new(),
        &mut store,
        &root,
        &api_key,
        &project_root,
        "Review src/main.rs for bugs. Report the bug with file and line.",
        &models,
        &mut observer,
        &chat::CancelToken::default(),
        &settings,
        &resolver,
        async |_summary| true,
    )
    .await
    .expect("live review should finish");
    eprintln!(
        "live review {} outcome={} tasks={:?} answer={:.300}",
        result.run_id, result.outcome, result.tasks, result.answer
    );
    let decisions = store.list_decisions(&result.run_id).unwrap();
    eprintln!(
        "decisions: {:?}",
        decisions
            .iter()
            .map(|d| &d.applied_event)
            .collect::<Vec<_>>()
    );
    assert!(!decisions.is_empty(), "at least one decision turn");
    assert_eq!(result.outcome, "completed", "review outcome: {result:?}");
    assert!(!result.answer.trim().is_empty(), "synthesized answer");
}
