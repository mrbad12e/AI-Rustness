//! Background sub-agent tests: overlap, cancellation, failure classification,
//! receipt gating, and rejection of unattended or invalid launches.
//!
//! Each test uses a real loopback provider and a disposable SQLite file. No
//! credentials or live endpoints are touched.

use super::*;

use chat_protocol::{ChatMessage, ChatObserver, Role, SessionOptions, SubagentInfo};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::{CancelToken, Dialect, SubagentHost, SubagentRequest, SubagentTarget, TurnMode};

/// A scratch directory that removes itself, including on test failure.
struct ScratchDir(std::path::PathBuf);

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch_dir(tag: &str) -> ScratchDir {
    let path = std::env::temp_dir().join(format!(
        "chat-bg-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&path).expect("create scratch dir");
    ScratchDir(path)
}

fn header_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|window| window == b"\r\n\r\n")
}

fn read_body(stream: &mut TcpStream) -> serde_json::Value {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    loop {
        let read = stream.read(&mut chunk).unwrap_or(0);
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..read]);
        if let Some(head) = header_end(&raw) {
            let text = String::from_utf8_lossy(&raw[..head]).to_ascii_lowercase();
            let length = text
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if raw.len() >= head + 4 + length {
                break;
            }
        }
    }
    let end = header_end(&raw).unwrap_or(0);
    let body = String::from_utf8_lossy(&raw[end.saturating_add(4)..]).to_string();
    serde_json::from_str(&body).unwrap_or(serde_json::Value::Null)
}

fn send_json(stream: &mut TcpStream, status: &str, body: serde_json::Value) {
    let text = body.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        text.len(),
        text
    );
}

/// Runs a loopback HTTP server that handles each request in its own thread.
fn spawn_server(
    handler: impl Fn(serde_json::Value, &mut TcpStream) + Send + Sync + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    listener.set_nonblocking(true).expect("nonblocking listener");
    let address = listener.local_addr().expect("local addr");
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let handler = Arc::clone(&handler);
                    std::thread::spawn(move || {
                        let body = read_body(&mut stream);
                        handler(body, &mut stream);
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => return,
            }
        }
    });
    format!("http://{address}")
}

fn reply(message: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "choices": [{"message": message}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    })
}

fn tool_call(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "type": "function",
        "function": {"name": name, "arguments": arguments.to_string()}
    })
}

fn tool_names(body: &serde_json::Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| {
                    tool["function"]["name"]
                        .as_str()
                        .or_else(|| tool["name"].as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn subagent_schema(body: &serde_json::Value) -> Option<serde_json::Value> {
    body["tools"].as_array()?.iter().find_map(|tool| {
        let name = tool["function"]["name"]
            .as_str()
            .or_else(|| tool["name"].as_str())?;
        if name != "subagent" {
            return None;
        }
        tool["function"]["parameters"]
            .as_object()
            .cloned()
            .map(serde_json::Value::Object)
            .or_else(|| tool.get("parameters").cloned())
    })
}

/// A host that resolves the installed `explorer` persona to the test endpoint.
struct TestHost;

impl SubagentHost for TestHost {
    fn resolve(
        &self,
        request: &SubagentRequest,
        parent: &store::Session,
    ) -> anyhow::Result<SubagentTarget> {
        if request.agent != "explorer" {
            anyhow::bail!("no installed agent named '{}'", request.agent);
        }
        Ok(SubagentTarget {
            provider: parent.provider.clone(),
            base_url: parent.base_url.clone(),
            api_key: String::new(),
            model: "child-model".to_string(),
            dialect: Dialect::OpenAi,
            agent: "explorer".to_string(),
            system_prompt: "Explore the repository read-only.".to_string(),
            global_instructions: String::new(),
            skills: String::new(),
            permissions: Vec::new(),
            thinking: Some(false),
            effort: None,
        })
    }
}

static TEST_HOST_VALUE: TestHost = TestHost;

/// Records parent-facing events so the test can prove workers never call back
/// into the parent observer as foreground children would.
#[derive(Default)]
struct ParentObserver {
    subagents: usize,
    infos: Vec<String>,
    warnings: Vec<String>,
    errors: Vec<String>,
}

impl ChatObserver for ParentObserver {
    fn subagent_started(&mut self, _child: &SubagentInfo) {
        self.subagents += 1;
    }
    fn info(&mut self, text: &str) {
        self.infos.push(text.to_string());
    }
    fn warning(&mut self, text: &str) {
        self.warnings.push(text.to_string());
    }
    fn error(&mut self, text: &str) {
        self.errors.push(text.to_string());
    }
}

const PARENT_TOOLS: &[&str] = &[
    "subagent",
    "background_poll",
    "background_kill",
    "read_file",
    "read_lines",
    "list_dir",
    "find_files",
    "grep",
    "write_file",
    "str_replace",
    "bash",
    "background_exec",
    "web_search",
    "list_subagents",
];

async fn run_parent(
    base_url: &str,
    tag: &str,
    mode: TurnMode,
    observer: &mut ParentObserver,
) -> (store::Store, store::Session, ScratchDb, crate::TurnReport) {
    let (mut store, mut session, scratch) = denial_fixture(base_url, &[], tag);
    // A parent-only grant must not appear on the worker's child row.
    session.sandbox_grants = vec![permissions::AccessGrant::write(
        "/var/tmp/parent-background-grant-only",
    )];
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let mut history = vec![ChatMessage::new(Role::USER, "Delegate the work.")];
    let mut next_seq = 1;
    let names: Vec<String> = PARENT_TOOLS.iter().map(|name| name.to_string()).collect();
    let report = crate::subagent::TEST_HOST
        .scope(
            &TEST_HOST_VALUE,
            crate::with_turn_mode(
                mode,
                crate::run_turn_with(
                    &reqwest::Client::new(),
                    &mut session,
                    "",
                    &options,
                    &mut history,
                    &mut next_seq,
                    &mut store,
                    observer,
                    &mut permissions::DenyApprover,
                    &names,
                    &CancelToken::default(),
                    None,
                ),
            ),
        )
        .await
        .expect("parent turn should complete");
    (store, session, scratch, report)
}

fn tool_rows(store: &mut store::Store, session_id: &str) -> Vec<store::StoredMessage> {
    store
        .load_session(session_id)
        .expect("load session")
        .messages
        .into_iter()
        .filter(|message| message.role == "tool")
        .collect()
}

fn job_id_from_receipt(text: &str) -> String {
    let start = text
        .find("background job ")
        .expect("receipt names the job")
        + "background job ".len();
    let rest = &text[start..];
    let end = rest
        .find(|ch: char| !ch.is_ascii_alphanumeric())
        .unwrap_or(rest.len());
    assert!(rest[..end].starts_with("ag"), "agent job id: {}", &rest[..end]);
    rest[..end].to_string()
}

fn session_id_from_report(text: &str) -> String {
    let start = text.find("(session ").expect("report names the child session") + "(session ".len();
    let rest = &text[start..];
    let end = rest.find(')').unwrap_or(rest.len());
    rest[..end].trim().to_string()
}

fn wait_terminal(owner: &str, id: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    let context = tools::ToolContext {
        owner: Some(owner.to_string()),
        ..tools::ToolContext::default()
    };
    loop {
        let report = tools::execute_tool_in(
            "background_poll",
            &serde_json::json!({ "id": id }),
            &context,
        )
        .unwrap_or_else(|error| panic!("poll {id}: {error}"));
        if report.contains("completed after")
            || report.contains("failed after")
            || report.contains("cancelled after")
        {
            return report;
        }
        assert!(
            Instant::now() < deadline,
            "job {id} did not settle; last report: {report}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn two_background_children_overlap_with_distinct_sessions_and_read_only_tools() {
    let scratch = scratch_dir("overlap");
    let file_a = scratch.0.join("a.txt");
    let file_b = scratch.0.join("b.txt");
    std::fs::write(&file_a, "alpha content from file a").unwrap();
    std::fs::write(&file_b, "beta content from file b").unwrap();

    struct State {
        parent_requests: AtomicUsize,
        child_stages: Mutex<HashMap<String, usize>>,
        captured_parent: Mutex<Vec<serde_json::Value>>,
        captured_child: Mutex<Vec<(String, serde_json::Value)>>,
        arrivals: Mutex<usize>,
        arrivals_cv: Condvar,
        overlapped: AtomicBool,
        file_a: String,
        file_b: String,
    }
    let state = Arc::new(State {
        parent_requests: AtomicUsize::new(0),
        child_stages: Mutex::new(HashMap::new()),
        captured_parent: Mutex::new(Vec::new()),
        captured_child: Mutex::new(Vec::new()),
        arrivals: Mutex::new(0),
        arrivals_cv: Condvar::new(),
        overlapped: AtomicBool::new(false),
        file_a: file_a.to_string_lossy().to_string(),
        file_b: file_b.to_string_lossy().to_string(),
    });
    let server_state = Arc::clone(&state);
    let base_url = spawn_server(move |body, stream| {
        let model = body["model"].as_str().unwrap_or_default().to_string();
        if model == "child-model" {
            let text = body.to_string();
            let task = if text.contains("Task A") {
                "A"
            } else if text.contains("Task B") {
                "B"
            } else {
                "?"
            };
            server_state
                .captured_child
                .lock()
                .unwrap()
                .push((task.to_string(), body.clone()));
            let stage = {
                let mut stages = server_state.child_stages.lock().unwrap();
                let entry = stages.entry(task.to_string()).or_insert(0);
                let stage = *entry;
                *entry += 1;
                stage
            };
            if stage == 0 {
                // Wait until both children have reached the provider before either
                // gets a reply: this is the overlap proof.
                let mut arrived = server_state.arrivals.lock().unwrap();
                *arrived += 1;
                if *arrived >= 2 {
                    server_state.arrivals_cv.notify_all();
                }
                let deadline = Instant::now() + Duration::from_secs(5);
                while *arrived < 2 {
                    let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    let (guard, _) = server_state
                        .arrivals_cv
                        .wait_timeout(arrived, left)
                        .unwrap();
                    arrived = guard;
                }
                if *arrived >= 2 {
                    server_state.overlapped.store(true, Ordering::SeqCst);
                }
                drop(arrived);
                let path = if task == "A" {
                    server_state.file_a.clone()
                } else {
                    server_state.file_b.clone()
                };
                send_json(
                    stream,
                    "200 OK",
                    reply(serde_json::json!({
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [
                            tool_call(&format!("read-{task}"), "read_file", serde_json::json!({"path": path}))
                        ]
                    })),
                );
            } else if stage == 1 {
                send_json(
                    stream,
                    "200 OK",
                    reply(serde_json::json!({
                        "role": "assistant",
                        "content": format!("Verified child answer for Task {task}")
                    })),
                );
            } else {
                send_json(
                    stream,
                    "500 Internal Server Error",
                    serde_json::json!({"error": {"message": "unexpected extra child request"}}),
                );
            }
            return;
        }
        let request_number = server_state.parent_requests.fetch_add(1, Ordering::SeqCst);
        server_state.captured_parent.lock().unwrap().push(body.clone());
        if request_number == 0 {
            send_json(
                stream,
                "200 OK",
                reply(serde_json::json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        tool_call(
                            "launch-a",
                            "subagent",
                            serde_json::json!({
                                "agent": "explorer",
                                "scope": "repo",
                                "task": "Task A: read file a.",
                                "background": true
                            })
                        ),
                        tool_call(
                            "launch-b",
                            "subagent",
                            serde_json::json!({
                                "agent": "explorer",
                                "scope": "repo",
                                "task": "Task B: read file b.",
                                "background": true
                            })
                        )
                    ]
                })),
            );
        } else {
            send_json(
                stream,
                "200 OK",
                reply(serde_json::json!({
                    "role": "assistant",
                    "content": "Parent finished."
                })),
            );
        }
    });

    let mut observer = ParentObserver::default();
    let (mut store, session, _db, report) = run_parent(
        &base_url,
        "overlap",
        TurnMode::interactive().with_background_subagents(true),
        &mut observer,
    )
    .await;
    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert_eq!(observer.subagents, 0, "a background child is not a foreground child");
    assert!(
        observer
            .infos
            .iter()
            .any(|line| line.contains("background sub-agent 'explorer' accepted")),
        "{:?}",
        observer.infos
    );
    assert!(observer.errors.is_empty(), "{:?}", observer.errors);

    let rows = tool_rows(&mut store, &session.id);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let mut job_ids = Vec::new();
    for row in &rows {
        let text = row.content.as_deref().unwrap_or_default();
        assert!(text.starts_with("[tool result: subagent]"), "{text}");
        assert!(text.contains("accepted"), "{text}");
        assert!(text.contains("not findings"), "{text}");
        assert!(!text.contains("Verified child answer"), "{text}");
        assert!(!text.contains("finished after"), "{text}");
        job_ids.push(job_id_from_receipt(text));
    }
    assert_ne!(job_ids[0], job_ids[1]);
    let listing = tools::list_background_jobs_for(&session.id);
    assert_eq!(listing.len(), 2, "{listing:?}");
    assert!(listing.iter().all(|job| job.kind == "agent" && job.label == "explorer"));
    let listed_ids: Vec<String> = listing.iter().map(|job| job.id.clone()).collect();
    assert!(listed_ids.contains(&job_ids[0]) && listed_ids.contains(&job_ids[1]));

    let done_a = wait_terminal(&session.id, &job_ids[0]);
    let done_b = wait_terminal(&session.id, &job_ids[1]);
    assert!(done_a.contains("completed after"), "{done_a}");
    assert!(done_b.contains("completed after"), "{done_b}");
    assert!(
        done_a.contains("Verified child answer for Task A"),
        "{done_a}"
    );
    assert!(
        done_b.contains("Verified child answer for Task B"),
        "{done_b}"
    );
    assert!(!done_a.contains("Verified child answer for Task B"), "{done_a}");
    assert!(!done_b.contains("Verified child answer for Task A"), "{done_b}");
    assert!(done_a.contains("sub-agent 'explorer' finished"), "{done_a}");
    let child_a_id = session_id_from_report(&done_a);
    let child_b_id = session_id_from_report(&done_b);
    assert_ne!(child_a_id, child_b_id);
    assert_ne!(child_a_id, session.id);
    assert_ne!(child_b_id, session.id);

    let child_a = store.load_session(&child_a_id).expect("load child a");
    let child_b = store.load_session(&child_b_id).expect("load child b");
    assert_eq!(child_a.session.parent_id, session.id);
    assert_eq!(child_b.session.parent_id, session.id);
    assert_eq!(child_a.session.agent, "explorer");
    assert_eq!(child_b.session.agent, "explorer");
    assert_eq!(child_a.session.model, "child-model");
    assert_eq!(child_b.session.model, "child-model");
    assert!(
        child_a.session.sandbox_grants.is_empty(),
        "parent grants must not leak into the child row"
    );
    assert!(child_b.session.sandbox_grants.is_empty());
    let child_a_text = child_a
        .messages
        .iter()
        .filter_map(|message| message.content.as_deref())
        .collect::<Vec<_>>()
        .join("\n");
    let child_b_text = child_b
        .messages
        .iter()
        .filter_map(|message| message.content.as_deref())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        child_a_text.contains("alpha content from file a"),
        "child A should have executed its read_file tool: {child_a_text}"
    );
    assert!(
        child_b_text.contains("beta content from file b"),
        "child B should have executed its read_file tool: {child_b_text}"
    );
    assert!(child_a_text.contains("Verified child answer for Task A"));
    assert!(child_b_text.contains("Verified child answer for Task B"));

    // No unsolicited child reports in the parent transcript.
    let parent_text = store
        .load_session(&session.id)
        .unwrap()
        .messages
        .iter()
        .filter_map(|message| message.content.as_deref())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!parent_text.contains("Verified child answer"), "{parent_text}");

    let captured_parent = state.captured_parent.lock().unwrap();
    assert_eq!(captured_parent.len(), 2);
    let schema = subagent_schema(&captured_parent[0]).expect("parent offered subagent");
    assert_eq!(
        schema["properties"]["background"]["type"], "boolean",
        "enabled interactive turn must advertise the opt-in parameter: {schema}"
    );
    let parent_receipt_text = capture_parent_text(&captured_parent[1]);
    assert!(parent_receipt_text.contains(&job_ids[0]), "{parent_receipt_text}");
    assert!(parent_receipt_text.contains(&job_ids[1]), "{parent_receipt_text}");

    let captured_child = state.captured_child.lock().unwrap();
    assert_eq!(captured_child.len(), 4, "two requests per child");
    let mut stages = HashMap::new();
    for (task, body) in captured_child.iter() {
        *stages.entry(task.clone()).or_insert(0usize) += 1;
        let names = tool_names(body);
        assert!(names.iter().any(|name| name == "read_file"), "{names:?}");
        assert!(names.iter().any(|name| name == "background_poll"), "{names:?}");
        assert!(names.iter().any(|name| name == "background_kill"), "{names:?}");
        for forbidden in [
            "write_file",
            "str_replace",
            "bash",
            "background_exec",
            "web_search",
            "subagent",
            "list_subagents",
        ] {
            assert!(
                !names.iter().any(|name| name == forbidden),
                "background child must not get {forbidden}: {names:?}"
            );
        }
        let schema = subagent_schema(body);
        assert!(schema.is_none(), "background child must not get subagent");
    }
    assert_eq!(stages.get("A"), Some(&2), "{stages:?}");
    assert_eq!(stages.get("B"), Some(&2), "{stages:?}");
    assert!(
        state.overlapped.load(Ordering::SeqCst),
        "both child requests should be in flight at the provider at once"
    );
    let task_a_tool_result = captured_child
        .iter()
        .filter(|(task, _)| task == "A")
        .map(|(_, body)| body.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(task_a_tool_result.contains("alpha content from file a"));
}

fn capture_parent_text(body: &serde_json::Value) -> String {
    body["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                .filter(|message| message["role"] == "tool")
                .filter_map(|message| message["content"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn cancelling_one_background_child_leaves_the_other_completed() {
    let scratch = scratch_dir("cancel");
    let file_a = scratch.0.join("a.txt");
    std::fs::write(&file_a, "alpha content").unwrap();
    let release_a = Arc::new((Mutex::new(false), Condvar::new()));
    let arrived_a = Arc::new((Mutex::new(false), Condvar::new()));

    struct State {
        parent_requests: AtomicUsize,
        child_stages: Mutex<HashMap<String, usize>>,
        release_a: Arc<(Mutex<bool>, Condvar)>,
        arrived_a: Arc<(Mutex<bool>, Condvar)>,
        file_a: String,
    }
    let state = Arc::new(State {
        parent_requests: AtomicUsize::new(0),
        child_stages: Mutex::new(HashMap::new()),
        release_a,
        arrived_a,
        file_a: file_a.to_string_lossy().to_string(),
    });
    let server_state = Arc::clone(&state);
    let base_url = spawn_server(move |body, stream| {
        let model = body["model"].as_str().unwrap_or_default();
        if model == "child-model" {
            let text = body.to_string();
            let task = if text.contains("Task A") { "A" } else { "B" };
            let stage = {
                let mut stages = server_state.child_stages.lock().unwrap();
                let entry = stages.entry(task.to_string()).or_insert(0);
                let stage = *entry;
                *entry += 1;
                stage
            };
            if task == "A" && stage == 0 {
                {
                    let (lock, cv) = &*server_state.arrived_a;
                    *lock.lock().unwrap() = true;
                    cv.notify_all();
                }
                let (lock, cv) = &*server_state.release_a;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = cv.wait(released).unwrap();
                }
                drop(released);
                send_json(
                    stream,
                    "200 OK",
                    reply(serde_json::json!({
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [tool_call("read-a", "read_file", serde_json::json!({"path": server_state.file_a}))]
                    })),
                );
            } else {
                send_json(
                    stream,
                    "200 OK",
                    reply(serde_json::json!({
                        "role": "assistant",
                        "content": format!("Verified child answer for Task {task}")
                    })),
                );
            }
            return;
        }
        let request_number = server_state.parent_requests.fetch_add(1, Ordering::SeqCst);
        if request_number == 0 {
            send_json(
                stream,
                "200 OK",
                reply(serde_json::json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        tool_call("launch-a", "subagent", serde_json::json!({
                            "agent": "explorer", "scope": "repo",
                            "task": "Task A: read file a.", "background": true
                        })),
                        tool_call("launch-b", "subagent", serde_json::json!({
                            "agent": "explorer", "scope": "repo",
                            "task": "Task B: report.", "background": true
                        }))
                    ]
                })),
            );
        } else {
            send_json(
                stream,
                "200 OK",
                reply(serde_json::json!({"role": "assistant", "content": "Parent finished."})),
            );
        }
    });

    let mut observer = ParentObserver::default();
    let (mut store, session, _db, report) = run_parent(
        &base_url,
        "cancel",
        TurnMode::interactive().with_background_subagents(true),
        &mut observer,
    )
    .await;
    assert!(report.failure.is_none(), "{:?}", report.failure);
    let rows = tool_rows(&mut store, &session.id);
    assert_eq!(rows.len(), 2);
    let job_a = job_id_from_receipt(rows[0].content.as_deref().unwrap_or_default());
    let job_b = job_id_from_receipt(rows[1].content.as_deref().unwrap_or_default());

    // Wait until child A's first request is waiting at the provider, then kill only A.
    {
        let (lock, cv) = &*state.arrived_a;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut arrived = lock.lock().unwrap();
        while !*arrived {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                panic!("child A never reached the provider");
            };
            let (guard, _) = cv.wait_timeout(arrived, left).unwrap();
            arrived = guard;
        }
    }
    let context = tools::ToolContext {
        owner: Some(session.id.clone()),
        ..tools::ToolContext::default()
    };
    let killed = tools::execute_tool_in(
        "background_kill",
        &serde_json::json!({ "id": job_a }),
        &context,
    )
    .expect("kill A");
    assert!(killed.contains("cancelling"), "{killed}");
    assert!(!killed.contains("stopped"), "{killed}");
    let repeat = tools::execute_tool_in(
        "background_kill",
        &serde_json::json!({ "id": job_a }),
        &context,
    )
    .expect("repeat kill A");
    assert!(repeat.contains("cleanup pending"), "{repeat}");

    // Release A's provider reply; it should observe cancellation instead of completing.
    {
        let (lock, cv) = &*state.release_a;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    let done_a = wait_terminal(&session.id, &job_a);
    assert!(done_a.contains("cancelled after"), "{done_a}");
    assert!(done_a.contains("cancelled"), "{done_a}");
    assert!(
        !done_a.contains("Verified child answer for Task A")
            || done_a.contains("[cancelled:"),
        "{done_a}"
    );
    let done_b = wait_terminal(&session.id, &job_b);
    assert!(done_b.contains("completed after"), "{done_b}");
    assert!(
        done_b.contains("Verified child answer for Task B"),
        "{done_b}"
    );
    assert!(!done_b.contains("cancelled"), "{done_b}");
}

#[tokio::test]
async fn a_background_child_failure_is_classified_as_failed() {
    struct State {
        parent_requests: AtomicUsize,
        child_requests: AtomicUsize,
    }
    let state = Arc::new(State {
        parent_requests: AtomicUsize::new(0),
        child_requests: AtomicUsize::new(0),
    });
    let server_state = Arc::clone(&state);
    let base_url = spawn_server(move |body, stream| {
        if body["model"] == "child-model" {
            server_state.child_requests.fetch_add(1, Ordering::SeqCst);
            send_json(
                stream,
                "400 Bad Request",
                serde_json::json!({"error": {"message": "child request rejected by test provider"}}),
            );
            return;
        }
        let request_number = server_state.parent_requests.fetch_add(1, Ordering::SeqCst);
        if request_number == 0 {
            send_json(
                stream,
                "200 OK",
                reply(serde_json::json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [tool_call("launch-fail", "subagent", serde_json::json!({
                        "agent": "explorer", "scope": "repo",
                        "task": "Task that fails.", "background": true
                    }))]
                })),
            );
        } else {
            send_json(
                stream,
                "200 OK",
                reply(serde_json::json!({"role": "assistant", "content": "Parent finished."})),
            );
        }
    });

    let mut observer = ParentObserver::default();
    let (mut store, session, _db, report) = run_parent(
        &base_url,
        "failed",
        TurnMode::interactive().with_background_subagents(true),
        &mut observer,
    )
    .await;
    assert!(report.failure.is_none(), "{:?}", report.failure);
    let rows = tool_rows(&mut store, &session.id);
    assert_eq!(rows.len(), 1);
    let id = job_id_from_receipt(rows[0].content.as_deref().unwrap_or_default());
    let failed = wait_terminal(&session.id, &id);
    assert!(failed.contains("failed after"), "{failed}");
    assert!(!failed.contains("completed after"), "{failed}");
    assert!(
        failed.contains("child request rejected by test provider")
            || failed.contains("[stopped:"),
        "failure caveat and provider reason should be visible: {failed}"
    );
    assert!(!failed.contains("Verified child answer"), "{failed}");
    assert!(state.child_requests.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn dropping_the_start_gate_aborts_the_worker_and_frees_the_slot() {
    struct State {
        child_requests: AtomicUsize,
    }
    let state = Arc::new(State {
        child_requests: AtomicUsize::new(0),
    });
    let server_state = Arc::clone(&state);
    let base_url = spawn_server(move |body, stream| {
        if body["model"] == "child-model" {
            server_state.child_requests.fetch_add(1, Ordering::SeqCst);
        }
        send_json(
            stream,
            "200 OK",
            reply(serde_json::json!({"role": "assistant", "content": "Done."})),
        );
    });

    let (store, session, _db) = denial_fixture(&base_url, &[], "gate");
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let request = SubagentRequest::parse(&serde_json::json!({
        "agent": "explorer", "scope": "repo", "task": "Task A", "background": true
    }))
    .expect("parse background request");
    let names: Vec<String> = PARENT_TOOLS.iter().map(|name| name.to_string()).collect();
    let launch = crate::subagent::TEST_HOST
        .scope(
            &TEST_HOST_VALUE,
            crate::with_turn_mode(
                TurnMode::interactive().with_background_subagents(true),
                async {
                    crate::background::launch(
                        &options,
                        &session,
                        "",
                        &store,
                        &names,
                        &request,
                        true,
                        false,
                    )
                },
            ),
        )
        .await
        .expect("launch reservation");
    // Drop the gate without persisting a receipt/releasing it.
    drop(launch);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        state.child_requests.load(Ordering::SeqCst),
        0,
        "an aborted launch must not call the provider"
    );
    let listing = tools::list_background_jobs_for(&session.id);
    assert!(listing.is_empty(), "aborted launch must free its slot: {listing:?}");
}

#[tokio::test]
async fn unattended_and_invalid_background_arguments_do_not_launch() {
    // A crafted `background: true` in a foreground (unattended/default) turn is
    // rejected, and the schema does not advertise the parameter.
    struct MustNotResolve;
    impl SubagentHost for MustNotResolve {
        fn resolve(
            &self,
            _request: &SubagentRequest,
            _parent: &store::Session,
        ) -> anyhow::Result<SubagentTarget> {
            panic!("a rejected background launch must not resolve a host target");
        }
    }
    static NO_HOST: MustNotResolve = MustNotResolve;
    struct State {
        parent_requests: AtomicUsize,
        child_requests: AtomicUsize,
        captured_parent: Mutex<Vec<serde_json::Value>>,
    }
    let state = Arc::new(State {
        parent_requests: AtomicUsize::new(0),
        child_requests: AtomicUsize::new(0),
        captured_parent: Mutex::new(Vec::new()),
    });
    let server_state = Arc::clone(&state);
    let base_url = spawn_server(move |body, stream| {
        if body["model"] == "child-model" {
            server_state.child_requests.fetch_add(1, Ordering::SeqCst);
        }
        let request_number = server_state.parent_requests.fetch_add(1, Ordering::SeqCst);
        server_state.captured_parent.lock().unwrap().push(body);
        if request_number == 0 {
            send_json(
                stream,
                "200 OK",
                reply(serde_json::json!({
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        tool_call("crafted-background", "subagent", serde_json::json!({
                            "agent": "explorer", "scope": "repo",
                            "task": "Task A", "background": true
                        })),
                        tool_call("crafted-string", "subagent", serde_json::json!({
                            "agent": "explorer", "scope": "repo",
                            "task": "Task B", "background": "false"
                        }))
                    ]
                })),
            );
        } else {
            send_json(
                stream,
                "200 OK",
                reply(serde_json::json!({"role": "assistant", "content": "Done."})),
            );
        }
    });
    let (mut store, mut session, _db) = denial_fixture(&base_url, &[], "unattended");
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let mut history = vec![ChatMessage::new(Role::USER, "Delegate.")];
    let mut next_seq = 1;
    let names: Vec<String> = PARENT_TOOLS.iter().map(|name| name.to_string()).collect();
    let report = crate::subagent::TEST_HOST
        .scope(
            &NO_HOST,
            crate::run_turn_with(
                &reqwest::Client::new(),
                &mut session,
                "",
                &options,
                &mut history,
                &mut next_seq,
                &mut store,
                &mut PrintObserver::default(),
                &mut permissions::DenyApprover,
                &names,
                &CancelToken::default(),
                None,
            ),
        )
        .await
        .expect("parent turn");
    assert!(report.failure.is_none(), "{:?}", report.failure);
    let rows = tool_rows(&mut store, &session.id);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let first = rows[0].content.as_deref().unwrap_or_default();
    assert!(first.starts_with("[tool error: subagent]"), "{first}");
    assert!(first.contains("not available in this turn"), "{first}");
    let second = rows[1].content.as_deref().unwrap_or_default();
    assert!(second.starts_with("[tool error: subagent]"), "{second}");
    assert!(second.contains("'background' must be true or false"), "{second}");
    assert_eq!(
        state.child_requests.load(Ordering::SeqCst),
        0,
        "rejected launches must not spend a child request"
    );
    assert!(tools::list_background_jobs_for(&session.id).is_empty());
    let captured = state.captured_parent.lock().unwrap();
    assert_eq!(captured.len(), 2);
    let schema = subagent_schema(&captured[0]).expect("subagent schema");
    assert!(
        schema["properties"].get("background").is_none(),
        "unattended schema must omit the background parameter: {schema}"
    );
}

#[tokio::test]
async fn unsupported_mode_scope_and_findings_flow_reject_background_without_reserving() {
    let (store, session, _db) = denial_fixture("http://127.0.0.1:1", &[], "reject-modes");
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let names: Vec<String> = PARENT_TOOLS.iter().map(|name| name.to_string()).collect();
    let parse = |args: serde_json::Value| SubagentRequest::parse(&args).expect("parse request");

    // Feature disabled: interactive but gate false.
    let request = parse(serde_json::json!({
        "agent": "explorer", "scope": "repo", "task": "Task A", "background": true
    }));
    let denied = crate::subagent::TEST_HOST
        .scope(
            &TEST_HOST_VALUE,
            crate::with_turn_mode(
                TurnMode::interactive(),
                async {
                    crate::background::launch(
                        &options,
                        &session,
                        "",
                        &store,
                        &names,
                        &request,
                        false,
                        false,
                    )
                },
            ),
        )
        .await
        .err()
        .expect("disabled feature must reject");
    assert!(denied.contains("not available in this turn"), "{denied}");

    // Non-interactive even if the feature flag is set.
    let denied = crate::subagent::TEST_HOST
        .scope(
            &TEST_HOST_VALUE,
            crate::with_turn_mode(
                TurnMode {
                    interactive: false,
                    background_subagents: true,
                },
                async {
                    crate::background::launch(
                        &options,
                        &session,
                        "",
                        &store,
                        &names,
                        &request,
                        true,
                        false,
                    )
                },
            ),
        )
        .await
        .err()
        .expect("unattended mode must reject");
    assert!(denied.contains("not available in this turn"), "{denied}");

    // scope "all" is not accepted for v1 background jobs.
    let all_scope = parse(serde_json::json!({
        "agent": "explorer", "scope": "all", "task": "Task A", "background": true
    }));
    let denied = crate::subagent::TEST_HOST
        .scope(
            &TEST_HOST_VALUE,
            crate::with_turn_mode(
                TurnMode::interactive().with_background_subagents(true),
                async {
                    crate::background::launch(
                        &options,
                        &session,
                        "",
                        &store,
                        &names,
                        &all_scope,
                        true,
                        false,
                    )
                },
            ),
        )
        .await
        .err()
        .expect("scope all must reject");
    assert!(denied.contains("scope: \"repo\""), "{denied}");

    // An inline-findings-required flow rejects background even when otherwise allowed.
    let denied = crate::subagent::TEST_HOST
        .scope(
            &TEST_HOST_VALUE,
            crate::with_turn_mode(
                TurnMode::interactive().with_background_subagents(true),
                async {
                    crate::background::launch(
                        &options,
                        &session,
                        "",
                        &store,
                        &names,
                        &request,
                        true,
                        true,
                    )
                },
            ),
        )
        .await
        .err()
        .expect("require_findings must reject");
    assert!(denied.contains("completed report inline"), "{denied}");

    // Missing background_poll/background_kill controls reject before reserving.
    let without_controls: Vec<String> = vec!["subagent".to_string(), "read_file".to_string()];
    let denied = crate::subagent::TEST_HOST
        .scope(
            &TEST_HOST_VALUE,
            crate::with_turn_mode(
                TurnMode::interactive().with_background_subagents(true),
                async {
                    crate::background::launch(
                        &options,
                        &session,
                        "",
                        &store,
                        &without_controls,
                        &request,
                        true,
                        false,
                    )
                },
            ),
        )
        .await
        .err()
        .expect("missing controls must reject");
    assert!(denied.contains("background_poll"), "{denied}");

    // Invalid agent fails during preparation before reservation.
    let missing_agent = parse(serde_json::json!({
        "agent": "missing", "scope": "repo", "task": "Task A", "background": true
    }));
    let denied = crate::subagent::TEST_HOST
        .scope(
            &TEST_HOST_VALUE,
            crate::with_turn_mode(
                TurnMode::interactive().with_background_subagents(true),
                async {
                    crate::background::launch(
                        &options,
                        &session,
                        "",
                        &store,
                        &names,
                        &missing_agent,
                        true,
                        false,
                    )
                },
            ),
        )
        .await
        .err()
        .expect("missing agent must reject");
    assert!(denied.contains("missing"), "{denied}");
    assert!(
        tools::list_background_jobs_for(&session.id).is_empty(),
        "rejected launches must leave no reservation"
    );
}

#[tokio::test]
async fn failed_worker_database_open_settles_failed_without_provider_call() {
    let provider_calls = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&provider_calls);
    let base_url = spawn_server(move |_body, stream| {
        calls.fetch_add(1, Ordering::SeqCst);
        send_json(
            stream,
            "500 Internal Server Error",
            serde_json::json!({"error": {"message": "no provider request expected"}}),
        );
    });
    let (store, session, db) = denial_fixture(&base_url, &[], "bg-store-open");
    let path = store.path().to_path_buf();
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let names: Vec<String> = PARENT_TOOLS.iter().map(|name| name.to_string()).collect();
    let request = SubagentRequest::parse(&serde_json::json!({
        "agent": "explorer",
        "scope": "repo",
        "task": "Task with a broken worker database.",
        "background": true
    }))
    .expect("parse background request");
    let launch = crate::subagent::TEST_HOST
        .scope(
            &TEST_HOST_VALUE,
            crate::with_turn_mode(
                TurnMode::interactive().with_background_subagents(true),
                async {
                    crate::background::launch(
                        &options, &session, "", &store, &names, &request, true, false,
                    )
                },
            ),
        )
        .await
        .expect("launch accepted");
    let job_id = job_id_from_receipt(&launch.receipt);

    // Replace the selected database path with a directory after the parent opened it:
    // the worker's own connection must fail, not open a default database or retry.
    std::fs::remove_file(&path).expect("remove scratch db for fault injection");
    std::fs::create_dir(&path).expect("make db path a directory");
    let _fault_dir = ScratchDir(path);
    drop(db);
    launch.gate.release();

    let report = wait_terminal(&session.id, &job_id);
    assert!(report.contains("failed after"), "{report}");
    assert!(report.contains("could not open the session database"), "{report}");
    assert!(report.contains("no provider request was made"), "{report}");
    assert_eq!(provider_calls.load(Ordering::SeqCst), 0);

    // The failed job released its reservation: another launch cannot be refused for quota.
    let probe = tools::reserve_agent_job(&session.id, "explorer", Arc::new(|| {}))
        .expect("failed worker must release its slot");
    tools::release_agent_reservation(&session.id, &probe);
}

#[test]
fn background_parser_rejects_non_boolean_and_keeps_foreground_default() {
    let omitted = SubagentRequest::parse(&serde_json::json!({
        "agent": "explorer", "scope": "repo", "task": "Task A"
    }))
    .expect("omitted background");
    assert!(!omitted.background);
    let false_value = SubagentRequest::parse(&serde_json::json!({
        "agent": "explorer", "scope": "repo", "task": "Task A", "background": false
    }))
    .expect("false background");
    assert!(!false_value.background);
    let true_value = SubagentRequest::parse(&serde_json::json!({
        "agent": "explorer", "scope": "repo", "task": "Task A", "background": true
    }))
    .expect("true background");
    assert!(true_value.background);
    for invalid in [
        serde_json::json!("false"),
        serde_json::json!(false.to_string()),
        serde_json::json!(null),
        serde_json::json!(1),
        serde_json::json!(0),
    ] {
        let error = SubagentRequest::parse(&serde_json::json!({
            "agent": "explorer", "scope": "repo", "task": "Task A", "background": invalid
        }))
        .expect_err("non-boolean background must fail");
        assert!(
            format!("{error:#}").contains("'background' must be true or false"),
            "{error:#}"
        );
    }
}
