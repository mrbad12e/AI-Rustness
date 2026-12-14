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

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "swarm-hermetic-{tag}-{}",
            uuid::Uuid::now_v7()
        ));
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

/// The fake provider: one JSON reply per request, with a long body so the clip fires.
struct FakeProvider {
    url: String,
    requests: Requests,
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
            let request = serde_json::from_slice(&buffer[start..]).unwrap();
            let round = {
                let mut log = requests.lock().unwrap();
                log.push(request);
                log.len()
            };
            // Ignore the offered list on each no-tools task, then finish after
            // the tool result so the test can inspect the refusal on the wire.
            let message = if matches!(round, 2 | 4) {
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

async fn provider() -> FakeProvider {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("binding a loopback port");
    let addr: SocketAddr = listener.local_addr().expect("local address");
    let requests = Requests::default();
    tokio::spawn(serve(listener, Arc::clone(&requests)));
    FakeProvider {
        url: format!("http://{addr}"),
        requests,
    }
}

/// A host that sends every worker to the fake provider.
struct FakeHost {
    url: String,
}

static HOST_INSTALLED: std::sync::Once = std::sync::Once::new();

impl WorkerHost for FakeHost {
    fn resolve(&self, spec: &WorkerSpec) -> Result<WorkerTarget, String> {
        Ok(WorkerTarget {
            provider: "fake".to_string(),
            base_url: self.url.clone(),
            model: "fake-model".to_string(),
            dialect: "openai".to_string(),
            api_key: "fake-key".to_string(),
            agent: spec.agent.clone(),
            persona: String::new(),
        })
    }
}

fn setup(scratch: &Scratch) -> (Store, String) {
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
    (store, run_id)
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
            capability: if matches!(id, "t2" | "t3") { "none" } else { "repo_readonly" },
            write_scopes: &[],
            depends_on: &depends,
            exclusive,
        })
        .expect("creating a task");
}

#[tokio::test]
async fn a_run_executes_in_order_reuses_a_workers_session_and_finishes() {
    let scratch = Scratch::new("run");
    let fake = provider().await;
    let url = fake.url.clone();
    HOST_INSTALLED.call_once(|| {
        assert!(
            set_worker_host(Box::new(FakeHost { url })),
            "the host is installed once per process"
        );
    });

    let (mut store, run_id) = setup(&scratch);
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
        finished.reports.iter().all(|report| report.contains("[report clipped")),
        "a truncated report says so: {:?}",
        finished.reports
    );
    let requests = fake.requests.lock().unwrap();
    assert_eq!(requests.len(), 6);
    let offered = requests[0]["tools"].as_array().unwrap();
    assert!(offered.iter().any(|tool| tool["function"]["name"] == "read_file"));
    for forbidden in ["grep", "write_file", "spawn", "web_search"] {
        assert!(!offered.iter().any(|tool| tool["function"]["name"] == forbidden));
    }
    // t2 reuses the builder; t3 starts a fresh docs session.
    for index in [1, 3] {
        for request in &requests[index..=index + 1] {
            assert!(request["tools"].is_null() || request["tools"] == serde_json::json!([]));
        }
        let result = requests[index + 1]["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(result["role"], "tool");
        assert!(result["content"].as_str().unwrap().contains("denied"), "{result}");
    }

    // Every task completed, in dependency order.
    let tasks = store.list_tasks(&run_id).expect("tasks");
    assert!(
        tasks.iter().all(|task| task.status == TaskStatus::Completed),
        "{:?}",
        tasks.iter().map(|task| (&task.id, task.status)).collect::<Vec<_>>()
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

    let run = store.get_run(&run_id).expect("the run").expect("it exists");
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
