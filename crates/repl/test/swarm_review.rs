use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use chat::{CancelToken, ChatMessage, ChatObserver, Role};
use serde_json::json;
use store::{NewSession, Session, Store};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

static LOCK: Mutex<()> = Mutex::new(());
static HOST_URL: Mutex<String> = Mutex::new(String::new());
static HOST_INSTALLED: OnceLock<()> = OnceLock::new();
static SCRATCH_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "repl-swarm-review-{tag}-{}-{}",
            std::process::id(),
            SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("project")).unwrap();
        Self(dir)
    }

    fn db(&self) -> std::path::PathBuf {
        self.0.join("harness.db")
    }

    fn project(&self) -> String {
        self.0.join("project").display().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct TestHost;

impl ::swarm::WorkerHost for TestHost {
    fn resolve(&self, spec: &::swarm::WorkerSpec) -> Result<::swarm::WorkerTarget, String> {
        Ok(::swarm::WorkerTarget {
            provider: spec.provider.clone(),
            base_url: HOST_URL.lock().unwrap().clone(),
            model: spec.model.clone(),
            dialect: "openai".to_string(),
            api_key: "fake-key".to_string(),
            agent: spec.agent.clone(),
            persona: String::new(),
            global_instructions: String::new(),
            permissions: Vec::new(),
        })
    }
}

fn install_host(url: &str) {
    *HOST_URL.lock().unwrap() = url.to_string();
    HOST_INSTALLED.get_or_init(|| {
        let _ = ::swarm::set_worker_host(Box::new(TestHost));
    });
}

fn root_session(db: &Scratch, url: &str) -> (Store, Session) {
    let mut store = Store::open(db.db()).unwrap();
    let session = store
        .create_session(NewSession {
            provider: "fake",
            base_url: url,
            model: "root-model",
            dialect: "openai",
            cwd: &db.project(),
            system_prompt: "root chat",
            options_json: "{}",
            context_window: 128_000,
            permissions: &[],
            parent_id: "",
            agent: "",
        })
        .unwrap();
    (store, session)
}

fn settings() -> ::swarm::DecisionSettings {
    ::swarm::DecisionSettings {
        provider: Some("fake".to_string()),
        model: Some("decision-model".to_string()),
        effort: None,
        wire: Some(::swarm::DecisionWire::Chat),
        max_rounds: 20,
        max_replans: 2,
        max_retries_per_task: 1,
    }
}

struct TestResolver {
    url: String,
    empty_key: bool,
}

impl ::swarm::decision::DecisionEndpointResolver for TestResolver {
    fn resolve(
        &self,
        selection: &::swarm::decision::EndpointSelection,
    ) -> anyhow::Result<::swarm::decision::ResolvedEndpoint> {
        let session = ::swarm::decision::endpoint::session_for(
            selection,
            &self.url,
            "openai",
            "/tmp/project",
        );
        Ok(::swarm::decision::ResolvedEndpoint {
            session,
            api_key: if self.empty_key {
                String::new()
            } else {
                "fake-decision-key".to_string()
            },
        })
    }
}

#[derive(Default)]
struct Script {
    reviews: usize,
}

fn find_headers_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

async fn scripted_provider() -> (
    String,
    Arc<Mutex<Vec<serde_json::Value>>>,
    Arc<Mutex<Script>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let script = Arc::new(Mutex::new(Script::default()));
    let reqs = Arc::clone(&requests);
    let scr = Arc::clone(&script);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let reqs = Arc::clone(&reqs);
            let scr = Arc::clone(&scr);
            tokio::spawn(async move {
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
                            let text = String::from_utf8_lossy(&buffer[..head]).to_lowercase();
                            let length = text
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
                reqs.lock().unwrap().push(request.clone());
                let format_name = request["response_format"]["json_schema"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let reply = if format_name == "swarm_plan" {
                    json!({
                        "tasks": [{
                            "title": "Inspect",
                            "brief": "Read the parser",
                            "acceptance": ["Report findings"],
                            "role": "builder"
                        }]
                    })
                    .to_string()
                } else if format_name == "swarm_decision_v1" {
                    let messages = request["messages"].as_array().unwrap();
                    let snapshot_text = messages
                        .iter()
                        .filter_map(|message| message["content"].as_str())
                        .find(|text| text.starts_with("Snapshot "))
                        .unwrap_or("");
                    let start = snapshot_text.find('{').unwrap();
                    let snapshot: serde_json::Value =
                        serde_json::from_str(&snapshot_text[start..]).unwrap();
                    let snapshot_id = snapshot["snapshot_id"].as_str().unwrap().to_string();
                    let trigger = snapshot["trigger"].as_str().unwrap_or("");
                    let action = if trigger == "finish" {
                        let ids: Vec<String> = snapshot["evidence"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter(|entry| {
                                entry["accepted"] == true && entry["superseded"] == false
                            })
                            .filter_map(|entry| entry["id"].as_str().map(str::to_string))
                            .collect();
                        json!({
                            "type": "finish",
                            "answer": "All findings accepted",
                            "evidence_ids": ids,
                            "limitations": []
                        })
                    } else {
                        scr.lock().unwrap().reviews += 1;
                        let task = &snapshot["tasks"][0];
                        let task_id = task["id"].as_str().unwrap();
                        let attempt_id = task["latest_attempt_id"].as_str().unwrap();
                        let evidence_id = task["evidence_ids"][0].as_str().unwrap();
                        json!({
                            "type": "accept_result",
                            "task_id": task_id,
                            "attempt_id": attempt_id,
                            "evidence_ids": [evidence_id]
                        })
                    };
                    json!({
                        "version": 1,
                        "snapshot_id": snapshot_id,
                        "reason": "scripted decision",
                        "action": action
                    })
                    .to_string()
                } else {
                    "parser findings: no regressions".to_string()
                };
                let body = json!({
                    "choices": [{"message": {"role": "assistant", "content": reply}}],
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
    });
    (format!("http://{addr}"), requests, script)
}

#[derive(Default)]
struct Capture {
    info: Vec<String>,
    assistant: Vec<String>,
    warnings: Vec<String>,
}

impl ChatObserver for Capture {
    fn info(&mut self, text: &str) {
        self.info.push(text.to_string());
    }
    fn assistant(&mut self, text: &str) {
        self.assistant.push(text.to_string());
    }
    fn warning(&mut self, text: &str) {
        self.warnings.push(text.to_string());
    }
}

fn root_session_fixture() -> Session {
    Session {
        id: "root-session".to_string(),
        title: String::new(),
        provider: "fake".to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        model: "root-model".to_string(),
        dialect: "openai".to_string(),
        cwd: "/tmp/project".to_string(),
        system_prompt: String::new(),
        options_json: "{}".to_string(),
        context_summary: String::new(),
        compacted_until: -1,
        context_window: 0,
        permissions: Vec::new(),
        sandbox_grants: Vec::new(),
        parent_id: String::new(),
        agent: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

#[test]
fn native_review_refuses_ineligible_invocations_locally() {
    let root = root_session_fixture();
    let invocation =
        NativeReviewInvocation::interactive(&root, "Inspect the parser", "/tmp/project");
    assert!(validate_invocation(&invocation, true, true).is_ok());

    let empty = NativeReviewInvocation::interactive(&root, "   ", "/tmp/project");
    assert!(
        validate_invocation(&empty, true, true)
            .unwrap_err()
            .to_string()
            .contains("usage: @swarm-god")
    );
    assert!(
        validate_invocation(&invocation, false, true)
            .unwrap_err()
            .to_string()
            .contains("installed `swarm-god` agent persona")
    );
    assert!(
        validate_invocation(&invocation, true, false)
            .unwrap_err()
            .to_string()
            .contains("installed swarm decision layer")
    );

    let mut child = root.clone();
    child.parent_id = "parent".to_string();
    let child = NativeReviewInvocation::interactive(&child, "Inspect", "/tmp/project");
    assert!(
        validate_invocation(&child, true, true)
            .unwrap_err()
            .to_string()
            .contains("root session")
    );
}

#[tokio::test]
async fn native_review_preflight_refusals_create_no_run_or_transcript_entry() {
    let _lock = LOCK.lock().unwrap();
    let scratch = Scratch::new("preflight");
    let (url, requests, _script) = scripted_provider().await;
    install_host(&url);
    let (mut store, session) = root_session(&scratch, &url);
    let models = BTreeMap::new();
    let mut history = vec![ChatMessage::new(Role::SYSTEM, "root")];
    let mut next_seq = 1;
    let mut observer = Capture::default();
    let project = scratch.project();
    let invocation = NativeReviewInvocation::interactive(&session, "Review the parser", &project);

    // Missing credential: refused before any session/run/transcript write.
    let empty_key = TestResolver {
        url: url.clone(),
        empty_key: true,
    };
    let error = native_review_with_layer(
        &reqwest::Client::new(),
        &mut store,
        &session,
        "root-key",
        invocation,
        &models,
        &mut history,
        &mut next_seq,
        &mut observer,
        &CancelToken::default(),
        &settings(),
        &empty_key,
        true,
        async |_| panic!("no confirmation for a missing credential"),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("no credential"), "{error:#}");
    assert!(store.list_swarm_runs(10).unwrap().is_empty());
    let messages = store.load_session(&session.id).unwrap().messages;
    assert_eq!(messages.len(), 1, "only the original system row");
    assert_eq!(messages[0].role, "system");
    assert_eq!(history.len(), 1);
    assert_eq!(next_seq, 1);
    assert!(requests.lock().unwrap().is_empty());

    // Missing persona: same local refusal.
    let resolver = TestResolver {
        url: url.clone(),
        empty_key: false,
    };
    let invocation = NativeReviewInvocation::interactive(&session, "Review the parser", &project);
    let error = native_review_with_layer(
        &reqwest::Client::new(),
        &mut store,
        &session,
        "root-key",
        invocation,
        &models,
        &mut history,
        &mut next_seq,
        &mut observer,
        &CancelToken::default(),
        &settings(),
        &resolver,
        false,
        async |_| panic!("no confirmation without the persona"),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("persona"), "{error:#}");
    assert!(store.list_swarm_runs(10).unwrap().is_empty());
    assert_eq!(history.len(), 1);
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn native_review_confirms_persists_once_and_uses_the_decision_layer() {
    for accept in [false, true] {
        let _lock = LOCK.lock().unwrap();
        let scratch = Scratch::new(if accept { "accept" } else { "decline" });
        let (url, requests, _script) = scripted_provider().await;
        install_host(&url);
        let (mut store, session) = root_session(&scratch, &url);
        let resolver = TestResolver {
            url: url.clone(),
            empty_key: false,
        };
        let mut history = vec![ChatMessage::new(Role::SYSTEM, "root")];
        let mut next_seq = 1;
        let mut observer = Capture::default();
        let goal = "Review the parser";
        let project = scratch.project();
        let invocation = NativeReviewInvocation::interactive(&session, goal, &project);
        let summary_seen = Arc::new(Mutex::new(String::new()));
        let summary_seen_closure = Arc::clone(&summary_seen);
        let requests_during_confirm = Arc::new(Mutex::new(None));
        let requests_closure = Arc::clone(&requests);
        let requests_during_confirm_closure = Arc::clone(&requests_during_confirm);
        let result = native_review_with_layer(
            &reqwest::Client::new(),
            &mut store,
            &session,
            "root-key",
            invocation,
            &BTreeMap::new(),
            &mut history,
            &mut next_seq,
            &mut observer,
            &CancelToken::default(),
            &settings(),
            &resolver,
            true,
            async move |summary: String| {
                *summary_seen_closure.lock().unwrap() = summary;
                *requests_during_confirm_closure.lock().unwrap() =
                    Some(requests_closure.lock().unwrap().len());
                accept
            },
        )
        .await
        .unwrap();

        let summary = summary_seen.lock().unwrap().clone();
        assert!(summary.contains("Read-only swarm plan"), "{summary}");
        assert!(summary.contains("Inspect"), "{summary}");
        assert!(
            summary.contains("decision endpoint: fake/decision-model"),
            "{summary}"
        );
        assert!(summary.contains("limits:"), "{summary}");
        assert!(summary.contains("planning usage:"), "{summary}");
        assert_eq!(
            *requests_during_confirm.lock().unwrap(),
            Some(1),
            "confirmation happens after planning and before any worker/decision request"
        );

        let status = if accept { "completed" } else { "cancelled" };
        assert_eq!(result.outcome, status);
        // Worker replies also pass through the shared observer; the final
        // rendered result is the last assistant event and appears exactly once.
        let rendered = observer.assistant.last().expect("final assistant event");
        assert!(rendered.contains(&result.run_id), "{rendered}");
        assert!(rendered.contains(status), "{rendered}");
        assert_eq!(
            observer
                .assistant
                .iter()
                .filter(|text| text.contains(&result.run_id))
                .count(),
            1
        );

        // The owning transcript has the goal once and the final result once,
        // alongside the session's original system prompt.
        let loaded = store.load_session(&session.id).unwrap();
        assert_eq!(loaded.messages.len(), 3, "{:?}", loaded.messages);
        assert_eq!(loaded.messages[0].role, "system");
        assert_eq!(loaded.messages[1].role, "user");
        assert_eq!(loaded.messages[1].content.as_deref(), Some(goal));
        assert_eq!(loaded.messages[2].role, "assistant");
        assert_eq!(
            loaded.messages[2].content.as_deref(),
            Some(rendered.as_str())
        );
        assert_eq!(history.len(), 3);
        assert_eq!(history[1].role, Role::USER);
        assert_eq!(history[2].role, Role::ASSISTANT);
        // The chat endpoint itself is unchanged.
        assert_eq!(loaded.session.model, "root-model");
        assert_eq!(loaded.session.provider, "fake");

        let logged = requests.lock().unwrap();
        assert!(
            logged
                .iter()
                .all(|request| request["model"] == "decision-model"),
            "the root chat endpoint must not receive the review's requests"
        );
        if accept {
            assert_eq!(logged.len(), 4, "plan, worker, accept review, finish");
            assert_eq!(result.answer, "All findings accepted");
            assert_eq!(result.tasks[0].status, "completed");
            let run = store.get_run(&result.run_id).unwrap().unwrap();
            assert!(run.status == store::SwarmStatus::Completed);
            let events = store.list_events(&result.run_id, 0, 100).unwrap();
            let created = events
                .iter()
                .find(|event| event.event_type == "run_created")
                .unwrap();
            assert_eq!(created.payload_json["review_only"], true);
            let decisions = store.list_decisions(&result.run_id).unwrap();
            let applied: Vec<&str> = decisions
                .iter()
                .map(|decision| decision.applied_event.as_str())
                .collect();
            assert_eq!(applied, vec!["accept_result", "finish"]);
            let evidence = store.list_evidence(&result.run_id).unwrap();
            assert!(evidence.iter().any(|entry| entry.accepted));

            let before_events = store.list_events(&result.run_id, 0, 1000).unwrap().len();
            let before_messages = store.load_session(&session.id).unwrap().messages.len();
            let report = inspect_run(&store, &session.id, Some(&result.run_id)).unwrap();
            assert!(report.contains(&result.run_id), "{report}");
            assert!(report.contains("All findings accepted"), "{report}");
            assert!(report.contains("remaining"), "{report}");
            let latest = inspect_run(&store, &session.id, None).unwrap();
            assert!(latest.contains(&result.run_id), "{latest}");
            assert_eq!(
                store.list_events(&result.run_id, 0, 1000).unwrap().len(),
                before_events,
                "inspection appends no events"
            );
            assert_eq!(
                store.load_session(&session.id).unwrap().messages.len(),
                before_messages,
                "inspection appends no transcript messages"
            );
        } else {
            assert_eq!(logged.len(), 1, "decline dispatches no worker request");
            let run = store.get_run(&result.run_id).unwrap().unwrap();
            assert!(run.status == store::SwarmStatus::Cancelled);
            assert!(store.list_workers(&result.run_id).unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn native_review_cancellation_before_confirmation_makes_no_worker_request() {
    let _lock = LOCK.lock().unwrap();
    let scratch = Scratch::new("cancel");
    let (url, requests, _script) = scripted_provider().await;
    install_host(&url);
    let (mut store, session) = root_session(&scratch, &url);
    let resolver = TestResolver {
        url: url.clone(),
        empty_key: false,
    };
    let cancel = CancelToken::default();
    let cancel_for_confirm = cancel.clone();
    let mut history = vec![ChatMessage::new(Role::SYSTEM, "root")];
    let mut next_seq = 1;
    let mut observer = Capture::default();
    let project = scratch.project();
    let invocation = NativeReviewInvocation::interactive(&session, "Review the parser", &project);
    let result = native_review_with_layer(
        &reqwest::Client::new(),
        &mut store,
        &session,
        "root-key",
        invocation,
        &BTreeMap::new(),
        &mut history,
        &mut next_seq,
        &mut observer,
        &cancel,
        &settings(),
        &resolver,
        true,
        async move |_summary| {
            cancel_for_confirm.cancel();
            true
        },
    )
    .await
    .unwrap();
    assert_eq!(result.outcome, "cancelled");
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert!(store.list_workers(&result.run_id).unwrap().is_empty());
    assert_eq!(observer.assistant.len(), 1);
    assert!(observer.assistant[0].contains(&result.run_id));
}
