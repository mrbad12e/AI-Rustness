//! End-to-end tests for the two native adapters.
//!
//! Every other test in this directory drives `run_turn` against an
//! **OpenAI-compatible** stub, so they pin the shared loop and prove nothing about
//! the dialects: a broken Anthropic body or a mis-decoded Gemini `functionCall`
//! would leave all of them green. These tests are the other half — a real
//! `run_turn`, a real loopback server, and a stub that answers in the provider's own
//! wire format.
//!
//! The request side is checked from inside the server: it reads the body it was
//! sent and asserts on it, which is the only way to prove *where* the system prompt
//! went and *what* the tool result was keyed by. A test that only inspected the
//! decoded reply would pass against a request the provider would reject.

use super::*;

/// One captured request: the path, the headers, and the parsed body.
struct Captured {
    path: String,
    headers: Vec<(String, String)>,
    body: serde_json::Value,
}

impl Captured {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// A stub server that answers each request with the next body in `replies`, and
/// records what it was sent.
///
/// `content_type` is what makes the streaming path decode SSE rather than JSON, so
/// the same server covers both.
fn serve(
    replies: Vec<String>,
    content_type: &'static str,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<Captured>>>) {
    let statuses: Vec<(&'static str, String)> =
        replies.into_iter().map(|body| ("200 OK", body)).collect();
    serve_statuses(statuses, content_type)
}

/// The same stub, with the status line spelled per reply.
///
/// A refusal has to arrive as a `4xx`: a `200` carrying an error body is a decode
/// failure, which is a different path (and deliberately not retried), so a test
/// that wants the *rejection* path needs the status.
fn serve_statuses(
    replies: Vec<(&'static str, String)>,
    content_type: &'static str,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<Captured>>>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let captured: Arc<Mutex<Vec<Captured>>> = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&captured);
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut served = 0usize;
        while Instant::now() < deadline {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            // Read the headers and then the body: a POST's `Content-Length` is what
            // says how much of the request is a body, and reading only the first
            // 8 KB is enough for these fixtures but would silently truncate a real
            // one, so the length is honoured.
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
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
            record.lock().unwrap().push(parse_request(&raw));

            let (status, body) = replies
                .get(served)
                .map(|(status, body)| (*status, body.clone()))
                .unwrap_or(("200 OK", String::new()));
            served += 1;
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            if served >= replies.len() {
                return;
            }
        }
    });
    (format!("http://{address}"), captured)
}

fn header_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|window| window == b"\r\n\r\n")
}

fn parse_request(raw: &[u8]) -> Captured {
    let end = header_end(raw).unwrap_or(0);
    let head = String::from_utf8_lossy(&raw[..end]).to_string();
    let body = String::from_utf8_lossy(&raw[end.saturating_add(4)..]).to_string();
    let mut lines = head.lines();
    let path = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or_default()
        .to_string();
    let headers = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_string(), value.trim().to_string()))
        })
        .collect();
    Captured {
        path,
        headers,
        body: serde_json::from_str(&body).unwrap_or(serde_json::Value::Null),
    }
}

#[tokio::test]
async fn malformed_foreground_delegation_is_persisted_and_returned_to_the_parent() {
    let (base_url, captured) = serve(
        vec![
            serde_json::json!({"choices":[{"message":{
                "role":"assistant", "content":null, "tool_calls":[{
                    "id":"bad-task", "type":"function",
                    "function":{"name":"subagent", "arguments":r#"{"agent":"explorer"}"#}
                }]
            }}]})
            .to_string(),
            r#"{"choices":[{"message":{"role":"assistant","content":"Done."}}]}"#.to_string(),
        ],
        "application/json",
    );
    let (mut store, mut session, _scratch) = denial_fixture(&base_url, &[], "bad-task");
    let mut history = vec![ChatMessage::new(Role::USER, "Delegate")];
    let report = run_turn_with(
        &reqwest::Client::new(),
        &mut session,
        "",
        &SessionOptions::from_json(r#"{"stream":false}"#),
        &mut history,
        &mut 1,
        &mut store,
        &mut PrintObserver::default(),
        &mut permissions::DenyApprover,
        &["subagent".to_string()],
        &CancelToken::default(),
        None,
        None,
    )
    .await
    .unwrap();
    assert!(report.failure.is_none(), "{:?}", report.failure);

    let loaded = store.load_session(&session.id).unwrap();
    let mut results = loaded.messages.iter().filter(|row| row.role == "tool");
    let result = results.next().unwrap();
    assert!(results.next().is_none());
    assert_eq!(result.tool_call_id.as_deref(), Some("bad-task"));
    let text = result.content.as_deref().unwrap();
    assert!(text.starts_with("[tool error: subagent]"), "{text}");
    assert!(text.contains("'task' is required"), "{text}");

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let reply = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(reply["tool_call_id"], "bad-task");
    assert_eq!(reply["content"], text);
}

#[tokio::test]
async fn init_runs_read_only_explorer_before_prompting_the_writer() {
    struct ExplorerHost;
    impl SubagentHost for ExplorerHost {
        fn resolve(
            &self,
            request: &SubagentRequest,
            parent: &store::Session,
        ) -> anyhow::Result<SubagentTarget> {
            assert_eq!(&request.agent, "explorer");
            assert_eq!(request.scope, SubagentScope::Repo);
            Ok(SubagentTarget {
                provider: parent.provider.clone(),
                base_url: parent.base_url.clone(),
                api_key: String::new(),
                model: "explorer-model".to_owned(),
                fallbacks: None,
                dialect: Dialect::OpenAi,
                agent: request.agent.clone(),
                system_prompt: "Explore the repository.".to_owned(),
                global_instructions: String::new(),
                skills: String::new(),
                permissions: Vec::new(),
                thinking: None,
                effort: None,
            })
        }
    }
    let tool = |id, name, args: serde_json::Value| serde_json::json!({"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}});
    let reply = |message| serde_json::json!({"choices":[{"message":message}]}).to_string();
    let (base_url, captured) = serve(
        vec![
            reply(
                serde_json::json!({"role":"assistant","content":null,"tool_calls":[
                    tool("inspect", "list_dir", serde_json::json!({"path":"/tmp", "max_results":1})),
                ]}),
            ),
            reply(
                serde_json::json!({"role":"assistant","content":"Verified test command: cargo test."}),
            ),
            reply(
                serde_json::json!({"role":"assistant","content":null,"tool_calls":[
                    tool("verify", "read_file", serde_json::json!({"path":"Cargo.toml"})),
                ]}),
            ),
            reply(
                serde_json::json!({"role":"assistant","content":null,"tool_calls":[
                    tool("wrong-target", "write_file", serde_json::json!({"path":"not-AGENTS.md","content":"must not write"})),
                ]}),
            ),
            reply(serde_json::json!({"role":"assistant","content":"Stopping without writing."})),
        ],
        "application/json",
    );
    let (mut store, mut session, _scratch) = denial_fixture(&base_url, &[], "init-explorer");
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let mut history = vec![ChatMessage::new(Role::USER, "Create AGENTS.md")];
    let report = crate::subagent::TEST_HOST
        .scope(&ExplorerHost, async {
            run_init_turn(
                &reqwest::Client::new(),
                &mut session,
                "",
                &options,
                &mut history,
                &mut 1,
                &mut store,
                &mut PrintObserver::default(),
                &mut permissions::DenyApprover,
                &CancelToken::default(),
            )
            .await
            .unwrap()
        })
        .await;
    assert_eq!(
        report.failure.as_deref(),
        Some("/init finished without creating AGENTS.md")
    );

    let captured = captured.lock().unwrap();
    assert_eq!(captured.len(), 5);
    assert_eq!(captured[0].body["model"], "explorer-model");
    let child_tools = captured[0].body["tools"].as_array().unwrap();
    assert!(
        child_tools
            .iter()
            .any(|tool| tool["function"]["name"] == "list_dir")
    );
    assert!(
        child_tools
            .iter()
            .all(|tool| tool["function"]["name"] != "write_file")
    );
    assert_eq!(captured[2].body["model"], "test-model");
    assert!(
        captured[2].body["messages"]
            .to_string()
            .contains("Verified test command: cargo test.")
    );
    let writer_tools = captured[2].body["tools"].as_array().unwrap();
    let mut names: Vec<_> = writer_tools
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "find_files",
            "grep",
            "list_dir",
            "read_file",
            "read_lines",
            "write_file"
        ]
    );
    assert!(
        captured[3].body["messages"]
            .to_string()
            .contains("[package]")
    );
    assert!(
        captured[4].body["messages"]
            .to_string()
            .contains("/init only permits creating AGENTS.md")
    );
}

/// A scratch store with one session on `dialect`, plus its cleanup guard.
fn session_on(
    dialect: chat_protocol::Dialect,
    base_url: &str,
    options: &SessionOptions,
) -> (store::Store, store::Session, ScratchDb) {
    let db = std::env::temp_dir().join(format!(
        "chat-dialect-{}-{}-{}.db",
        dialect.as_str(),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let mut store = store::Store::open(&db).unwrap();
    let session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url,
            model: "test-model",
            dialect: dialect.as_str(),
            cwd: "/tmp",
            system_prompt: "sys",
            options_json: &options.to_json(),
            context_window: 0,
            // Unrestricted, so these tests are about the wire format and not about
            // the permission policy.
            permissions: &[],
            ..store::NewSession::default()
        })
        .unwrap();
    (store, session, ScratchDb(db))
}

/// Runs one turn and returns its report plus the transcript.
async fn turn(
    session: &mut store::Session,
    options: &SessionOptions,
    store: &mut store::Store,
    base_url: &str,
) -> (crate::subagent::TurnReport, Vec<store::StoredMessage>) {
    let _ = base_url;
    let mut history = vec![
        ChatMessage::new(Role::SYSTEM, "sys"),
        ChatMessage::new(Role::USER, "go"),
    ];
    let mut next_seq = 1;
    let cancel = CancelToken::default();
    let mut observer = RecordingObserver::default();
    let mut approver = permissions::DenyApprover;
    let report = run_turn(
        &reqwest::Client::new(),
        session,
        "",
        options,
        &mut history,
        &mut next_seq,
        store,
        &mut observer,
        &mut approver,
        &Steering::default(),
        &cancel,
    )
    .await
    .expect("a turn that the provider answered is not an error");
    let loaded = store.load_session(&session.id).unwrap();
    (report, loaded.messages)
}

mod anthropic_gemini;
mod endpoints;
mod oneshot;
mod openai;
mod responses;
