//! The whole slice, hermetically: a scripted provider, a driven run, and the ledger
//! assertions the plan's "done when" names.
//!
//! No network and no API key: the provider is a tiny HTTP server on a loopback port,
//! and the host that resolves workers is installed by this test. What it proves:
//!
//! - dependency ordering (t2 starts only after t1, t4 only after its dependencies);
//! - a worker's **session is reused** for a second task of the same role (one session
//!   id, two attempts), which is the whole reason a role has a worker rather than an
//!   attempt;
//! - the report clip is announced, so a truncated answer is never mistaken for a short
//!   one;
//! - the run finishes `completed` when everything did.
//!
//! The driver runs attempts in plan order (see `run.rs`), so this cannot assert
//! wall-clock overlap of parallel builders; that needs the concurrent executor the
//! driver does not have yet.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

type Requests = Arc<Mutex<Vec<serde_json::Value>>>;

use crate::{Limits, RunOutcome, WorkerHost, WorkerSpec, WorkerTarget, drive, set_worker_host};
use store::{AttemptStatus, NewSwarmTask, Store, SwarmStatus, TaskStatus};

/// Serialises every hermetic test so they cannot collide on the process-wide
/// `set_worker_host` handle or the per-test provider URL. Each test installs its
/// own provider, drives the run, and only then releases the lock — so two tests
/// never point the host at different URLs at the same time.
static HERMETIC: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The worker host's URL, retargeted per test so each test drives its own
/// isolated provider. `set_worker_host` is `OnceLock`, so the host is installed
/// once and every test points it at its own provider URL just before driving.
static HOST_URL: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
static HOST_INSTALLED: std::sync::Once = std::sync::Once::new();

fn install_host() {
    HOST_INSTALLED.call_once(|| {
        let _ = set_worker_host(Box::new(FakeHost));
    });
}

/// Points the worker host at `url`. Called while [`HERMETIC`] is held, so no
/// other test is driving a provider at the same time.
fn point_host_at(url: &str) {
    *HOST_URL.lock().unwrap() = url.to_string();
}

/// The provider and its isolated request log for one test. Each test creates its
/// own, so no request log or round counter is shared between tests.
struct TestProvider {
    url: String,
    requests: Requests,
}

async fn test_provider() -> TestProvider {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("binding a loopback port");
    let addr: SocketAddr = listener.local_addr().expect("local address");
    let requests = Requests::default();
    tokio::spawn(serve(listener, Arc::clone(&requests)));
    TestProvider {
        url: format!("http://{addr}"),
        requests,
    }
}

/// A host that sends every worker to whatever URL `HOST_URL` currently holds.
/// Retargeted per test via [`point_host_at`].
struct FakeHost;

impl WorkerHost for FakeHost {
    fn resolve(&self, spec: &WorkerSpec) -> Result<WorkerTarget, String> {
        Ok(WorkerTarget {
            provider: "fake".to_string(),
            base_url: HOST_URL.lock().unwrap().clone(),
            model: "fake-model".to_string(),
            dialect: "openai".to_string(),
            api_key: "fake-key".to_string(),
            agent: spec.agent.clone(),
            persona: String::new(),
            global_instructions: String::new(),
            permissions: Vec::new(),
        })
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("swarm-hermetic-{tag}-{}", uuid::Uuid::now_v7()));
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
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn writable_review_is_rejected_before_confirmation() {
    let _lock = HERMETIC
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let scratch = Scratch::new("refused");
    let (mut store, seed, provider) = setup(&scratch).await;
    let owner = store
        .get_run(&seed)
        .unwrap()
        .unwrap()
        .orchestrator_session_id;
    let mut session = store.load_session(&owner).unwrap().session;
    session.base_url = provider.url;
    let result = crate::review(
        &reqwest::Client::new(),
        &mut store,
        &session,
        "fake-key",
        "/tmp/project",
        "writable-fixture",
        &std::collections::BTreeMap::new(),
        &mut chat::PrintObserver::default(),
        &chat::CancelToken::default(),
        async |_| panic!("a writable plan must never reach confirmation"),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(store.list_swarm_runs(10).unwrap().len(), 2);
    let run = store.latest_run_for_session(&owner).unwrap().unwrap();
    assert_eq!(run.status, SwarmStatus::Failed);
    assert!(store.list_tasks(&run.id).unwrap().is_empty());
}

#[tokio::test]
async fn review_drives_only_the_confirmed_run() {
    let _lock = HERMETIC
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for accept in [false, true] {
        let scratch = Scratch::new("review");
        let (mut store, seed, provider) = setup(&scratch).await;
        let owner = store
            .get_run(&seed)
            .unwrap()
            .unwrap()
            .orchestrator_session_id;
        let mut session = store.load_session(&owner).unwrap().session;
        session.base_url = provider.url.clone();
        let result = crate::review(
            &reqwest::Client::new(),
            &mut store,
            &session,
            "fake-key",
            "/tmp/project",
            "Review parser",
            &std::collections::BTreeMap::new(),
            &mut chat::PrintObserver::default(),
            &chat::CancelToken::default(),
            async |summary| {
                assert!(summary.contains("Inspect"));
                assert_eq!(provider.requests.lock().unwrap().len(), 1);
                accept
            },
        )
        .await
        .unwrap();
        assert_eq!(
            store.list_swarm_runs(10).unwrap().len(),
            2,
            "seed plus one review"
        );
        let status = if accept { "completed" } else { "cancelled" };
        assert_eq!(result.outcome, status);
        assert_eq!(result.tasks[0].status, status);
        assert_eq!(
            store
                .get_run(&result.run_id)
                .unwrap()
                .unwrap()
                .status
                .as_str(),
            status
        );
        if accept {
            assert!(crate::render(&result).contains("report #3"));
        } else {
            assert!(store.list_workers(&result.run_id).unwrap().is_empty());
            assert_eq!(provider.requests.lock().unwrap().len(), 1);
        }
    }
}

async fn serve(listener: tokio::net::TcpListener, requests: Requests) {
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let requests = Arc::clone(&requests);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 8192];
            // Read until the body's declared length has arrived, bounded so a stuck
            // request cannot hang the test.
            let mut expected = None;
            loop {
                let read = match socket.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                buffer.extend_from_slice(&chunk[..read]);
                if expected.is_none() {
                    if let Some(head) = find_headers_end(&buffer) {
                        let head = String::from_utf8_lossy(&buffer[..head]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        expected = Some((head.len() + 4 + length) as usize);
                    }
                }
                if expected.is_some_and(|expected| buffer.len() >= expected) {
                    break;
                }
            }
            let start = find_headers_end(&buffer).unwrap() + 4;
            let request: serde_json::Value = serde_json::from_slice(&buffer[start..]).unwrap();
            let planning = request.get("response_format").is_some();
            let writable = request["messages"].to_string().contains("writable-fixture");
            let round = {
                let mut log = requests.lock().unwrap();
                log.push(request);
                log.len()
            };
            let message = if planning && writable {
                serde_json::json!({
                    "role": "assistant",
                    "content": r#"{"tasks":[{"title":"Edit","brief":"Edit parser","acceptance":["Done"],"capability_profile":"repo_write","write_scopes":["src/**"]}]}"#
                })
            } else if planning {
                serde_json::json!({
                    "role": "assistant",
                    "content": r#"{"tasks":[{"title":"Inspect","brief":"Read the parser","acceptance":["Report findings"]}]}"#
                })
            } else if matches!(round, 2 | 4) {
                serde_json::json!({
                    "role": "assistant", "content": null,
                    "tool_calls": [{"id": "forced", "type": "function", "function": {
                        "name": "read_file", "arguments": r#"{"path":"README.md"}"#
                    }}]
                })
            } else {
                serde_json::json!({
                    "role": "assistant",
                    "content": format!("report #{round}: {}", "x".repeat(400))
                })
            };
            let body = serde_json::json!({
                "choices": [{"message": message}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5}
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.flush().await;
        });
    }
}

fn find_headers_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

async fn setup(scratch: &Scratch) -> (Store, String, TestProvider) {
    let provider = test_provider().await;
    point_host_at(&provider.url);
    install_host();
    let mut store = Store::open(scratch.db()).expect("opening the database");
    let orchestrator = store
        .create_session(store::NewSession {
            provider: "fake",
            base_url: "http://127.0.0.1:1",
            model: "fake-model",
            dialect: "openai",
            cwd: "/tmp/project",
            system_prompt: "orchestrator",
            options_json: "{}",
            context_window: 128_000,
            permissions: &[permissions::Rule::deny_tool("grep")],
            parent_id: "",
            agent: "swarm-god",
        })
        .expect("creating the orchestrator session");
    let run_id = uuid::Uuid::now_v7().to_string();
    store
        .create_run(
            &run_id,
            "owner",
            &orchestrator.id,
            "/tmp/project",
            SwarmStatus::Active,
            1,
        )
        .expect("creating the run");
    (store, run_id, provider)
}

fn add_task(
    store: &mut Store,
    run_id: &str,
    id: &str,
    index: usize,
    role: &str,
    depends_on: &[&str],
    exclusive: bool,
) {
    let depends: Vec<String> = depends_on.iter().map(|dep| dep.to_string()).collect();
    store
        .create_task(NewSwarmTask {
            run_id,
            id,
            plan_index: index,
            title: id,
            brief: "produce a report",
            acceptance: &[],
            role,
            agent: "",
            provider: "",
            model: "",
            capability: if matches!(id, "t2" | "t3") {
                "none"
            } else {
                "repo_readonly"
            },
            write_scopes: &[],
            depends_on: &depends,
            exclusive,
        })
        .expect("creating a task");
}

/// Binds a session for a role's worker, as the host does.
fn bind_worker_for_test(store: &mut Store, run_id: &str, role: &str) {
    let worker = store
        .ensure_worker(run_id, role, "", "fake", "fake-model")
        .expect("ensuring a worker");
    store
        .set_worker_session(&worker.id, &format!("session-{}-{role}", run_id))
        .expect("binding a session");
}

#[tokio::test]
async fn a_run_executes_in_order_reuses_a_workers_session_and_finishes() {
    let _lock = HERMETIC
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let scratch = Scratch::new("run");

    let (mut store, run_id, provider) = setup(&scratch).await;
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    add_task(&mut store, &run_id, "t2", 1, "builder", &["t1"], false);
    add_task(&mut store, &run_id, "t3", 2, "docs", &["t1", "t2"], false);
    add_task(&mut store, &run_id, "t4", 3, "verify", &["t3"], true);

    let limits = Limits {
        // Small enough that the fake provider's 400-character answer is clipped, so
        // the announcement is exercised rather than assumed.
        max_report_chars: 40,
        ..Limits::default()
    };
    let client = reqwest::Client::new();
    let mut observer = chat::PrintObserver::default();
    let finished = drive(
        &client,
        &mut store,
        &run_id,
        "/tmp/project",
        &limits,
        &mut observer,
        &chat::CancelToken::default(),
    )
    .await
    .expect("the run should finish");

    assert_eq!(finished.outcome, RunOutcome::Completed);
    assert_eq!(finished.reports.len(), 4, "one report per task");
    assert!(
        finished
            .reports
            .iter()
            .all(|report| report.contains("[report clipped")),
        "a truncated report says so: {:?}",
        finished.reports
    );
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 6);
    let offered = requests[0]["tools"].as_array().unwrap();
    assert!(
        offered
            .iter()
            .any(|tool| tool["function"]["name"] == "read_file")
    );
    for forbidden in ["grep", "write_file", "spawn", "web_search"] {
        assert!(
            !offered
                .iter()
                .any(|tool| tool["function"]["name"] == forbidden)
        );
    }
    // t2 reuses the builder; t3 starts a fresh docs session.
    for index in [1, 3] {
        for request in &requests[index..=index + 1] {
            assert!(request["tools"].is_null() || request["tools"] == serde_json::json!([]));
        }
        let result = requests[index + 1]["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(result["role"], "tool");
        let content = result["content"].as_str().unwrap();
        assert!(
            content.contains("this tool was not offered for this turn"),
            "{content}"
        );
    }

    // Every task completed, in dependency order.
    let tasks = store.list_tasks(&run_id).expect("tasks");
    assert!(
        tasks
            .iter()
            .all(|task| task.status == TaskStatus::Completed),
        "{:?}",
        tasks
            .iter()
            .map(|task| (&task.id, task.status))
            .collect::<Vec<_>>()
    );
    let started: Vec<String> = store
        .list_events(&run_id, 0, 1000)
        .expect("events")
        .into_iter()
        .filter(|event| event.event_type == "attempt_started")
        .map(|event| event.task_id)
        .collect();
    assert_eq!(started, vec!["t1", "t2", "t3", "t4"], "{started:?}");

    // The builder role's two tasks reused one session: that is the payoff of a worker
    // per role rather than a session per attempt.
    let attempts = store
        .list_attempts(&run_id)
        .expect("attempts")
        .into_iter()
        .filter(|attempt| attempt.status == AttemptStatus::Completed)
        .collect::<Vec<_>>();
    assert_eq!(attempts.len(), 4);
    let builder_sessions: Vec<&str> = attempts
        .iter()
        .filter(|attempt| attempt.task_id == "t1" || attempt.task_id == "t2")
        .map(|attempt| attempt.session_id.as_str())
        .collect();
    assert_eq!(builder_sessions.len(), 2);
    assert_eq!(
        builder_sessions[0], builder_sessions[1],
        "one role, one session, two attempts"
    );
    // And the docs worker has its own, distinct session.
    let docs_session = attempts
        .iter()
        .find(|attempt| attempt.task_id == "t3")
        .map(|attempt| attempt.session_id.clone())
        .expect("t3 ran");
    assert_ne!(docs_session, builder_sessions[0].to_string());

    // The worker's session names its orchestrator as parent, so the run channel
    // (`mailbox_send`) resolves the worker to the run instead of "no run".
    let run = store.get_run(&run_id).expect("the run").expect("it exists");
    for session_id in [builder_sessions[0], docs_session.as_str()] {
        let row = store
            .load_session_row(session_id)
            .expect("reading a worker session");
        assert_eq!(
            row.parent_id, run.orchestrator_session_id,
            "worker session {session_id} must name the orchestrator as parent"
        );
    }
    assert_eq!(run.status, SwarmStatus::Completed);
    let kinds: Vec<String> = store
        .list_events(&run_id, 0, 1000)
        .expect("events")
        .into_iter()
        .map(|event| event.event_type)
        .collect();
    for expected in [
        "worker_created",
        "task_ready",
        "attempt_started",
        "attempt_completed",
        "run_finished",
    ] {
        assert!(
            kinds.iter().any(|kind| kind == expected),
            "missing {expected}: {kinds:?}"
        );
    }
}

#[tokio::test]
async fn a_reused_worker_reports_this_attempt_not_the_previous_one() {
    let _lock = HERMETIC
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let scratch = Scratch::new("report-isolation");

    let (mut store, run_id, _provider) = setup(&scratch).await;
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    add_task(&mut store, &run_id, "t2", 1, "builder", &["t1"], false);

    let limits = Limits {
        max_report_chars: usize::MAX,
        ..Limits::default()
    };
    let client = reqwest::Client::new();
    let mut observer = chat::PrintObserver::default();
    let finished = drive(
        &client,
        &mut store,
        &run_id,
        "/tmp/project",
        &limits,
        &mut observer,
        &chat::CancelToken::default(),
    )
    .await
    .expect("the run should finish");

    assert_eq!(finished.outcome, RunOutcome::Completed);
    assert_eq!(finished.reports.len(), 2);
    // Each report is for its own task, not the previous task's answer lingering in
    // the shared session.
    assert!(
        finished.reports[0].contains("report #1"),
        "t1's report is t1's answer: {:?}",
        finished.reports[0]
    );
    assert!(
        finished.reports[1].contains("report #3"),
        "t2's report is t2's answer, not t1's: {:?}",
        finished.reports[1]
    );
}

#[tokio::test]
async fn an_interrupted_run_recovers_and_reports_waiting() {
    let _lock = HERMETIC.lock().unwrap();
    let scratch = Scratch::new("recover-waiting");

    let (mut store, run_id, _provider) = setup(&scratch).await;
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    add_task(&mut store, &run_id, "t2", 1, "builder", &["t1"], false);
    bind_worker_for_test(&mut store, &run_id, "builder");

    let first = crate::decide(&mut store, &run_id, &Limits::default()).expect("a pass");
    let attempt = first.starts[0].attempt.clone();
    let task_id = first.starts[0].task.id.clone();

    // Simulate an interrupted turn: `start_attempt` in `decide` already left the
    // attempt Running with no live process to drive it. Recovery must fail it
    // rather than retrying it.
    // Recovering (as on restart) fails the interrupted attempt; the run now waits.
    let recovery = crate::recover(&mut store, &run_id).expect("recovering");
    assert_eq!(recovery.interrupted, vec![attempt.id.clone()]);
    assert_eq!(
        store.get_attempt(&attempt.id).unwrap().unwrap().status,
        AttemptStatus::Failed
    );
    assert_eq!(
        store.get_task(&run_id, &task_id).unwrap().unwrap().status,
        TaskStatus::Failed
    );

    // A second recovery changes nothing: no repeated execution, no occupied slot.
    let again = crate::recover(&mut store, &run_id).expect("recovering twice");
    assert!(
        again.interrupted.is_empty(),
        "no repeat: {:?}",
        again.interrupted
    );
    assert_eq!(store.provider_in_flight(&run_id, "fake").unwrap(), 0);
}

/// Records the progress narrative a driven run emits, so the transcript the user
/// reads can be asserted rather than eyeballed.
#[derive(Default)]
struct RecordingObserver {
    /// Every `info` line, in order.
    notes: Vec<String>,
    /// The attribution stack, so a missing `attribution_end` shows up as a
    /// non-empty stack rather than as a silently inherited label.
    open: Vec<String>,
    /// What each `tool_call` was attributed to, paired with the tool name.
    calls: Vec<(String, String)>,
}

impl chat_protocol::ChatObserver for RecordingObserver {
    fn info(&mut self, text: &str) {
        self.notes.push(text.to_string());
    }

    fn attribution(&mut self, who: &str) {
        self.open.push(who.to_string());
    }

    fn attribution_end(&mut self) {
        self.open.pop();
    }

    fn tool_call(&mut self, name: &str, _arguments: &str) {
        let owner = self.open.last().cloned().unwrap_or_default();
        self.calls.push((owner, name.to_string()));
    }
}

#[tokio::test]
async fn every_attempt_is_labelled_with_its_plan_position() {
    let _lock = HERMETIC
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let scratch = Scratch::new("progress");

    let (mut store, run_id, _provider) = setup(&scratch).await;
    add_task(&mut store, &run_id, "t1", 0, "builder", &[], false);
    add_task(&mut store, &run_id, "t2", 1, "builder", &["t1"], false);

    let client = reqwest::Client::new();
    let mut observer = RecordingObserver::default();
    drive(
        &client,
        &mut store,
        &run_id,
        "/tmp/project",
        &Limits::default(),
        &mut observer,
        &chat::CancelToken::default(),
    )
    .await
    .expect("the run should finish");

    // Each task is announced once, by position in the plan. `add_task` writes
    // `title = id`, so the label carries the id the plan used.
    let labels: Vec<&String> = observer
        .notes
        .iter()
        .filter(|note| note.starts_with("task "))
        .collect();
    assert_eq!(
        labels,
        vec!["task 1/2 \u{b7} t1", "task 2/2 \u{b7} t2"],
        "one labelled announcement per task, in plan order: {:?}",
        observer.notes
    );
    assert_eq!(observer.open, Vec::<String>::new(), "every block is closed");

    // The label is what the worker's tool calls are attributed to, so the TUI
    // transcript says which task produced a line. `repo_readonly` offers read_file,
    // so there is at least one call to attribute.
    assert!(
        !observer.calls.is_empty(),
        "the fake provider should call tools"
    );
    for (owner, tool) in &observer.calls {
        assert!(
            owner.starts_with("task "),
            "{tool} ran with no task attribution: {owner:?}"
        );
    }
}

// --- Decision layer loopback fixture -----------------------------------------

use crate::decision::endpoint::session_for;
use crate::decision::{
    DecisionEndpointResolver, DecisionSettings, DecisionWire, EndpointSelection, ResolvedEndpoint,
};

struct ScriptedDecisionResolver {
    url: String,
}

impl DecisionEndpointResolver for ScriptedDecisionResolver {
    fn resolve(&self, selection: &EndpointSelection) -> anyhow::Result<ResolvedEndpoint> {
        Ok(ResolvedEndpoint {
            session: session_for(selection, &self.url, "openai", "/tmp/project"),
            api_key: "fake-decision-key".to_string(),
        })
    }
}

#[derive(Default)]
struct DecisionScript {
    t1_reviews: usize,
    accepted: Vec<String>,
}

async fn decision_provider() -> (String, Requests, Arc<Mutex<DecisionScript>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let requests = Requests::default();
    let script = Arc::new(Mutex::new(DecisionScript::default()));
    tokio::spawn(serve_decision(
        listener,
        Arc::clone(&requests),
        Arc::clone(&script),
    ));
    (format!("http://{addr}"), requests, script)
}

async fn serve_decision(
    listener: tokio::net::TcpListener,
    requests: Requests,
    script: Arc<Mutex<DecisionScript>>,
) {
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let requests = Arc::clone(&requests);
        let script = Arc::clone(&script);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 8192];
            let mut expected = None;
            loop {
                let read = match socket.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                buffer.extend_from_slice(&chunk[..read]);
                if expected.is_none() {
                    if let Some(head) = find_headers_end(&buffer) {
                        let head_text = String::from_utf8_lossy(&buffer[..head]).to_lowercase();
                        let length = head_text
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        expected = Some(head + 4 + length);
                    }
                }
                if expected.is_some_and(|expected| buffer.len() >= expected) {
                    break;
                }
            }
            let start = find_headers_end(&buffer).unwrap() + 4;
            let request: serde_json::Value = serde_json::from_slice(&buffer[start..]).unwrap();
            let format_name = request["response_format"]["json_schema"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let content = {
                let mut log = requests.lock().unwrap();
                log.push(request.clone());
                log.len()
            };
            let _ = content;
            let reply_text = if format_name == "swarm_plan" {
                serde_json::json!({
                    "tasks": [
                        {"title": "Inspect", "brief": "Read the parser", "acceptance": ["Report findings"], "role": "builder"},
                        {"title": "Verify", "brief": "Verify the findings", "acceptance": ["Confirm findings"], "role": "docs", "depends_on": [0]}
                    ]
                })
                .to_string()
            } else if format_name == "swarm_decision_v1" {
                let messages = request["messages"].as_array().unwrap();
                let snapshot_text = messages
                    .iter()
                    .filter_map(|message| message["content"].as_str())
                    .find(|text| text.starts_with("Snapshot "))
                    .unwrap_or("");
                let json_start = snapshot_text.find('{').unwrap();
                let snapshot: serde_json::Value =
                    serde_json::from_str(&snapshot_text[json_start..]).unwrap();
                let snapshot_id = snapshot["snapshot_id"].as_str().unwrap().to_string();
                let trigger = snapshot["trigger"].as_str().unwrap_or("");
                let focus = snapshot["focus_task"].as_str().unwrap_or("");
                let task = snapshot["tasks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|task| task["id"] == focus)
                    .cloned()
                    .unwrap_or_else(|| snapshot["tasks"][0].clone());
                let task_id = task["id"].as_str().unwrap_or("");
                let attempt_id = task["latest_attempt_id"].as_str().unwrap_or("");
                let action = if trigger == "finish" {
                    let mut ids = Vec::new();
                    for entry in snapshot["evidence"].as_array().unwrap() {
                        if entry["accepted"] == true && entry["superseded"] == false {
                            ids.push(entry["id"].as_str().unwrap().to_string());
                        }
                    }
                    script.lock().unwrap().accepted = ids.clone();
                    serde_json::json!({
                        "type": "finish",
                        "answer": "T1 and T2 accepted",
                        "evidence_ids": ids,
                        "limitations": []
                    })
                } else if task_id == "t1" {
                    let mut state = script.lock().unwrap();
                    state.t1_reviews += 1;
                    if state.t1_reviews == 1 {
                        serde_json::json!({
                            "type": "request_revision",
                            "task_id": "t1",
                            "attempt_id": attempt_id,
                            "instructions": "Identify a failing input."
                        })
                    } else {
                        let evidence_id = task["evidence_ids"][0].as_str().unwrap().to_string();
                        state.accepted.push(evidence_id.clone());
                        serde_json::json!({
                            "type": "accept_result",
                            "task_id": "t1",
                            "attempt_id": attempt_id,
                            "evidence_ids": [evidence_id]
                        })
                    }
                } else {
                    let evidence_id = task["evidence_ids"][0].as_str().unwrap().to_string();
                    script.lock().unwrap().accepted.push(evidence_id.clone());
                    serde_json::json!({
                        "type": "accept_result",
                        "task_id": task_id,
                        "attempt_id": attempt_id,
                        "evidence_ids": [evidence_id]
                    })
                };
                serde_json::json!({
                    "version": 1,
                    "snapshot_id": snapshot_id,
                    "reason": "scripted decision",
                    "action": action
                })
                .to_string()
            } else {
                let task_message = request["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|message| message["content"].as_str())
                    .find(|text| text.starts_with("# Task:"))
                    .unwrap_or("")
                    .to_string();
                if task_message.contains("Verify") {
                    "report t2: depends on t1".to_string()
                } else {
                    "report t1: parser findings".to_string()
                }
            };
            let message = serde_json::json!({"role": "assistant", "content": reply_text});
            let body = serde_json::json!({
                "choices": [{"message": message}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5}
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.flush().await;
        });
    }
}

#[tokio::test]
async fn decision_layer_blocks_dependents_until_revision_is_accepted() {
    let _lock = HERMETIC
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let scratch = Scratch::new("decision");
    let (url, requests, _script) = decision_provider().await;
    point_host_at(&url);
    install_host();
    let mut store = Store::open(scratch.db()).expect("opening the database");
    let root = store
        .create_session(store::NewSession {
            provider: "fake",
            base_url: &url,
            model: "root-model",
            dialect: "openai",
            cwd: "/tmp/project",
            system_prompt: "",
            options_json: "{}",
            context_window: 128_000,
            permissions: &[],
            parent_id: "",
            agent: "",
        })
        .expect("creating the root session");
    let resolver = ScriptedDecisionResolver { url: url.clone() };
    // This fixture serves the chat-completions decision shape.
    let mut settings = DecisionSettings::default();
    settings.wire = Some(DecisionWire::Chat);
    let models = std::collections::BTreeMap::new();
    let mut observer = chat::PrintObserver::default();
    let result = crate::review_with_decision(
        &reqwest::Client::new(),
        &mut store,
        &root,
        "root-key",
        "/tmp/project",
        "Review the parser",
        &models,
        &mut observer,
        &chat::CancelToken::default(),
        &settings,
        &resolver,
        async |_summary| true,
    )
    .await
    .expect("the decided review should finish");

    assert_eq!(result.outcome, "completed", "{:?}", result.tasks);
    assert_eq!(result.answer, "T1 and T2 accepted");
    assert!(
        result.tasks.iter().all(|task| task.status == "completed"),
        "{:?}",
        result.tasks
    );

    // The decision endpoint planned, reviewed and synthesized; workers stayed on
    // their own endpoint.
    let logged = requests.lock().unwrap();
    let mut seen_verify = false;
    let mut t1_accept_seen = false;
    for request in logged.iter() {
        let format_name = request["response_format"]["json_schema"]["name"]
            .as_str()
            .unwrap_or_default();
        if format_name == "swarm_plan" || format_name == "swarm_decision_v1" {
            assert_eq!(
                request["model"].as_str(),
                Some("nvidia/nemotron-3.5-decision-8b")
            );
        }
        let task_msg = request["messages"]
            .as_array()
            .map(|messages| {
                messages
                    .iter()
                    .filter_map(|message| message["content"].as_str())
                    .find(|text| text.starts_with("# Task:"))
                    .unwrap_or("")
                    .to_string()
            })
            .unwrap_or_default();
        if task_msg.contains("Verify") {
            seen_verify = true;
            assert!(
                task_msg.contains("Accepted dependency evidence"),
                "t2 must receive accepted t1 evidence: {task_msg}"
            );
            assert!(
                task_msg.contains("parser findings"),
                "t2 must see the accepted report: {task_msg}"
            );
            assert!(t1_accept_seen, "t2 started before t1 was accepted");
        }
        if format_name == "swarm_decision_v1" {
            let snapshot_text = request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|message| message["content"].as_str())
                .find(|text| text.starts_with("Snapshot "))
                .unwrap_or("");
            if let Some(start) = snapshot_text.find('{') {
                if let Ok(snapshot) =
                    serde_json::from_str::<serde_json::Value>(&snapshot_text[start..])
                {
                    let reason = request["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(|message| message["content"].as_str())
                        .find(|text| text.starts_with("Snapshot "))
                        .unwrap_or("");
                    let _ = reason;
                    if let Some(action) = snapshot.pointer("/tasks/0") {
                        let _ = action;
                    }
                    // Track the model's request_revision/accept sequence from the
                    // returned script: the second t1 review accepted it.
                    let _ = snapshot;
                }
            }
            // The scripted resolver only produces accept after revision; mark the
            // acceptance when the decision snapshot has an active t1 evidence.
            if let Some(text) = request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|message| message["content"].as_str())
                .find(|text| text.starts_with("Snapshot "))
            {
                if let Some(start) = text.find('{') {
                    if let Ok(snapshot) = serde_json::from_str::<serde_json::Value>(&text[start..])
                    {
                        let t1_active = snapshot["tasks"][0]["evidence_ids"]
                            .as_array()
                            .map(|ids| !ids.is_empty())
                            .unwrap_or(false);
                        let first = snapshot["tasks"][0]["retries_used"].as_u64().unwrap_or(0);
                        if snapshot["trigger"] == "result_review"
                            && t1_active
                            && first >= 1
                            && snapshot["focus_task"] == "t1"
                        {
                            t1_accept_seen = true;
                        }
                    }
                }
            }
        }
    }
    assert!(seen_verify, "t2 never ran");
    assert!(t1_accept_seen, "t1 was never accepted");

    let run = store.get_run(&result.run_id).unwrap().unwrap();
    assert_ne!(
        run.orchestrator_session_id, root.id,
        "decision session is distinct"
    );
    let decisions = store.list_decisions(&result.run_id).unwrap();
    assert_eq!(decisions.len(), 4, "{decisions:?}");
    assert_eq!(decisions[0].applied_event, "request_revision");
    assert_eq!(decisions[1].applied_event, "accept_result");
    assert_eq!(decisions[2].applied_event, "accept_result");
    assert_eq!(decisions[3].applied_event, "finish");
    assert!(
        decisions
            .iter()
            .all(|decision| decision.model == "nvidia/nemotron-3.5-decision-8b")
    );
    let evidence = store.list_evidence(&result.run_id).unwrap();
    assert_eq!(
        evidence.len(),
        3,
        "one superseded revision, two accepted results"
    );
    let accepted: Vec<_> = evidence.iter().filter(|entry| entry.accepted).collect();
    assert_eq!(accepted.len(), 2);
    assert_eq!(
        accepted
            .iter()
            .map(|entry| entry.task_id.as_str())
            .collect::<Vec<_>>(),
        vec!["t1", "t2"]
    );
    let superseded = evidence.iter().find(|entry| entry.superseded).unwrap();
    assert_eq!(superseded.task_id, "t1");
}

// --- `/v1/decisions` wire fixture ---------------------------------------------

async fn decisions_wire_provider() -> (String, Requests, Arc<Mutex<DecisionScript>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let requests = Requests::default();
    let script = Arc::new(Mutex::new(DecisionScript::default()));
    tokio::spawn(serve_decisions_wire(
        listener,
        Arc::clone(&requests),
        Arc::clone(&script),
    ));
    (format!("http://{addr}"), requests, script)
}

async fn serve_decisions_wire(
    listener: tokio::net::TcpListener,
    requests: Requests,
    script: Arc<Mutex<DecisionScript>>,
) {
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let requests = Arc::clone(&requests);
        let script = Arc::clone(&script);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 8192];
            let mut expected = None;
            loop {
                let read = match socket.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                buffer.extend_from_slice(&chunk[..read]);
                if expected.is_none() {
                    if let Some(head) = find_headers_end(&buffer) {
                        let head_text = String::from_utf8_lossy(&buffer[..head]).to_lowercase();
                        let length = head_text
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        expected = Some(head + 4 + length);
                    }
                }
                if expected.is_some_and(|expected| buffer.len() >= expected) {
                    break;
                }
            }
            let head_end = find_headers_end(&buffer).unwrap();
            let head_text = String::from_utf8_lossy(&buffer[..head_end]).to_lowercase();
            let path = head_text
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("")
                .to_string();
            let request: serde_json::Value =
                serde_json::from_slice(&buffer[head_end + 4..]).unwrap();
            let format_name = request["response_format"]["json_schema"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            requests.lock().unwrap().push(request.clone());

            let body = if path.ends_with("/decisions") {
                let input = request["input"].as_str().unwrap_or("");
                let json_start = input.find('{').unwrap();
                let snapshot: serde_json::Value =
                    serde_json::from_str(&input[json_start..]).unwrap();
                let trigger = snapshot["trigger"].as_str().unwrap_or("");
                let focus = snapshot["focus_task"].as_str().unwrap_or("");
                let task = snapshot["tasks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|task| task["id"] == focus)
                    .cloned()
                    .unwrap_or_else(|| snapshot["tasks"][0].clone());
                let task_id = task["id"].as_str().unwrap_or("");
                let attempt_id = task["latest_attempt_id"].as_str().unwrap_or("");
                let choice = if trigger == "finish" {
                    let ids: Vec<String> = snapshot["evidence"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|entry| entry["accepted"] == true && entry["superseded"] == false)
                        .map(|entry| entry["id"].as_str().unwrap().to_string())
                        .collect();
                    script.lock().unwrap().accepted = ids;
                    "finish".to_string()
                } else if task_id == "t1" {
                    let mut state = script.lock().unwrap();
                    state.t1_reviews += 1;
                    if state.t1_reviews == 1 {
                        format!("request_revision|t1|{attempt_id}")
                    } else {
                        let evidence_id = task["evidence_ids"][0].as_str().unwrap().to_string();
                        state.accepted.push(evidence_id.clone());
                        format!("accept_result|t1|{attempt_id}|{evidence_id}")
                    }
                } else {
                    let evidence_id = task["evidence_ids"][0].as_str().unwrap().to_string();
                    script.lock().unwrap().accepted.push(evidence_id.clone());
                    format!("accept_result|{task_id}|{attempt_id}|{evidence_id}")
                };
                serde_json::json!({
                    "model": request["model"],
                    "answers": [{
                        "type": "choice",
                        "name": "action",
                        "choice": choice,
                        "probabilities": [{"value": choice, "probability": 0.95}],
                        "confidence": 0.95
                    }],
                    "usage": {"input_tokens": 135, "output_tokens": 1, "total_tokens": 136}
                })
                .to_string()
            } else if format_name == "swarm_plan" {
                let content = serde_json::json!({
                    "tasks": [
                        {"title": "Inspect", "brief": "Read the parser", "acceptance": ["Report findings"], "role": "builder"},
                        {"title": "Verify", "brief": "Verify the findings", "acceptance": ["Confirm findings"], "role": "docs", "depends_on": [0]}
                    ]
                })
                .to_string();
                serde_json::json!({
                    "choices": [{"message": {"role": "assistant", "content": content}}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5}
                })
                .to_string()
            } else {
                let task_message = request["messages"]
                    .as_array()
                    .map(|messages| {
                        messages
                            .iter()
                            .filter_map(|message| message["content"].as_str())
                            .find(|text| text.starts_with("# Task:"))
                            .unwrap_or("")
                            .to_string()
                    })
                    .unwrap_or_default();
                let content = if task_message.contains("Verify") {
                    "report t2: depends on t1".to_string()
                } else {
                    "report t1: parser findings".to_string()
                };
                serde_json::json!({
                    "choices": [{"message": {"role": "assistant", "content": content}}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5}
                })
                .to_string()
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.flush().await;
        });
    }
}

#[tokio::test]
async fn decisions_wire_selects_candidates_and_maps_them_to_actions() {
    let _lock = HERMETIC
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let scratch = Scratch::new("decisions-wire");
    let (url, requests, _script) = decisions_wire_provider().await;
    point_host_at(&url);
    install_host();
    let mut store = Store::open(scratch.db()).expect("opening the database");
    let root = store
        .create_session(store::NewSession {
            provider: "fake",
            base_url: &url,
            model: "root-model",
            dialect: "openai",
            cwd: "/tmp/project",
            system_prompt: "",
            options_json: "{}",
            context_window: 128_000,
            permissions: &[],
            parent_id: "",
            agent: "",
        })
        .expect("creating the root session");
    let resolver = ScriptedDecisionResolver { url: url.clone() };
    let mut settings = DecisionSettings::default();
    settings.wire = Some(DecisionWire::Decisions);
    let models = std::collections::BTreeMap::new();
    let mut observer = chat::PrintObserver::default();
    let result = crate::review_with_decision(
        &reqwest::Client::new(),
        &mut store,
        &root,
        "root-key",
        "/tmp/project",
        "Review the parser",
        &models,
        &mut observer,
        &chat::CancelToken::default(),
        &settings,
        &resolver,
        async |_summary| true,
    )
    .await
    .expect("the decided review should finish");

    assert_eq!(result.outcome, "completed", "{:?}", result.tasks);
    assert!(
        result.answer.contains("parser findings"),
        "{}",
        result.answer
    );

    let logged = requests.lock().unwrap();
    let mut decision_requests = 0;
    let mut chat_decision_requests = 0;
    let mut planning_requests = 0;
    for request in logged.iter() {
        if request.get("questions").is_some() {
            decision_requests += 1;
            assert_eq!(
                request["model"].as_str(),
                Some("nvidia/nemotron-3.5-decision-8b")
            );
            assert!(
                request.get("messages").is_none(),
                "decisions wire must not send messages"
            );
            assert!(
                request["input"]
                    .as_str()
                    .is_some_and(|text| text.contains("Snapshot "))
            );
            let questions = request["questions"].as_array().unwrap();
            assert_eq!(questions.len(), 1);
            assert_eq!(questions[0]["type"], "choice");
            assert_eq!(questions[0]["name"], "action");
            let choices = questions[0]["choices"].as_array().unwrap();
            assert!(!choices.is_empty());
            assert!(choices.iter().all(|choice| choice["value"].is_string()));
        }
        let format_name = request["response_format"]["json_schema"]["name"]
            .as_str()
            .unwrap_or_default();
        if format_name == "swarm_plan" {
            planning_requests += 1;
            assert_eq!(request["model"].as_str(), Some("root-model"));
        }
        if format_name == "swarm_decision_v1" {
            chat_decision_requests += 1;
        }
    }
    assert_eq!(
        planning_requests, 1,
        "planning uses the chat session endpoint"
    );
    assert_eq!(decision_requests, 4, "revision, two accepts and finish");
    assert_eq!(
        chat_decision_requests, 0,
        "no chat-completions decision turns"
    );
    let decisions = store.list_decisions(&result.run_id).unwrap();
    assert_eq!(decisions.len(), 4, "{decisions:?}");
    assert_eq!(decisions[0].applied_event, "request_revision");
    assert_eq!(decisions[1].applied_event, "accept_result");
    assert_eq!(decisions[2].applied_event, "accept_result");
    assert_eq!(decisions[3].applied_event, "finish");
}

// --- Live `/v1/decisions` check ----------------------------------------------
// Ignored: needs a saved `nvidia` credential in `~/.agents/credential/config.json`.
// It never prints the key.

struct LiveCredentialResolver {
    base_url: String,
    api_key: String,
}

impl DecisionEndpointResolver for LiveCredentialResolver {
    fn resolve(&self, selection: &EndpointSelection) -> anyhow::Result<ResolvedEndpoint> {
        Ok(ResolvedEndpoint {
            session: session_for(selection, &self.base_url, "openai", "/tmp/project"),
            api_key: self.api_key.clone(),
        })
    }
}

#[tokio::test]
#[ignore = "needs a saved nvidia credential and network access"]
async fn live_decisions_endpoint_maps_a_choice_to_an_action() {
    let home = std::env::var("HOME").expect("HOME set");
    let path = std::path::Path::new(&home).join(".agents/credential/config.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        eprintln!("skipping live decisions check: no saved credential file");
        return;
    };
    let config: serde_json::Value = serde_json::from_str(&text).expect("credential config is JSON");
    let Some(nvidia) = config.get("nvidia") else {
        eprintln!("skipping live decisions check: no saved nvidia provider");
        return;
    };
    let Some(api_key) = nvidia["key"].as_str().map(str::to_string) else {
        eprintln!("skipping live decisions check: no nvidia key");
        return;
    };
    let Some(base_url) = nvidia["base_url"].as_str().map(str::to_string) else {
        eprintln!("skipping live decisions check: no nvidia base_url");
        return;
    };
    let resolver = LiveCredentialResolver { base_url, api_key };
    let selection = EndpointSelection {
        provider: "nvidia".to_string(),
        model: crate::decision::settings::DEFAULT_MODEL.to_string(),
        effort: None,
    };
    let snapshot = serde_json::json!({
        "snapshot_id": "live-r1-d1",
        "run_revision": 1,
        "goal": "Review the parser",
        "trigger": "result_review",
        "focus_task": "t1",
        "tasks": [{
            "id": "t1", "title": "Inspect", "brief": "Read the parser",
            "acceptance": ["Report findings"], "depends_on": [],
            "status": "awaiting_review", "latest_attempt_id": "a1",
            "evidence_ids": ["e-t1-a1"], "retries_used": 0, "retries_remaining": 2
        }],
        "evidence": [{
            "id": "e-t1-a1", "task_id": "t1", "attempt_id": "a1",
            "status": "completed", "accepted": false, "superseded": false,
            "excerpt": "The parser reads tokens from stdin.", "truncation": null
        }],
        "actions": ["accept_result", "request_revision", "fail", "finish"]
    })
    .to_string();
    let response = crate::decision::model::propose(
        &reqwest::Client::new(),
        &resolver,
        &selection,
        "live-r1-d1",
        &snapshot,
        None,
        DecisionWire::Decisions,
        &chat::CancelToken::default(),
    )
    .await
    .expect("live decisions request");
    eprintln!("usage: {:?}", response.usage);
    let reply = response.reply.expect("mapped decision reply");
    eprintln!(
        "snapshot={} reason={} action={:?}",
        reply.snapshot_id, reply.reason, reply.action
    );
    assert_eq!(reply.snapshot_id, "live-r1-d1");
    assert!(!reply.reason.is_empty());
    assert!(matches!(
        reply.action,
        crate::DecisionAction::AcceptResult { .. }
            | crate::DecisionAction::RequestRevision { .. }
            | crate::DecisionAction::Fail { .. }
    ));
}
