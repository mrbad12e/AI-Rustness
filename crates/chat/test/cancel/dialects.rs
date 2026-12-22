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
    assert_eq!(captured.len(), 4);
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
    assert_eq!(writer_tools.len(), 1);
    assert_eq!(writer_tools[0]["function"]["name"], "write_file");
    assert!(
        captured[3].body["messages"]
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

#[tokio::test]
async fn repeated_miss_hint_reaches_the_next_request_and_transcript_once() {
    use serde_json::json;
    let args = json!({"pattern":"absent_identifier_39802", "path":"Cargo.toml"});
    let calls: Vec<_> = (0..4)
        .map(|id| {
            json!({
                "id":format!("c{id}"), "type":"function",
                "function":{"name":"grep","arguments":args.to_string()}
            })
        })
        .collect();
    let reply = |message| json!({"choices":[{"message":message}]}).to_string();
    let (url, captured) = serve(
        vec![
            reply(json!({"role":"assistant","tool_calls":calls})),
            reply(json!({"role":"assistant","content":"done"})),
        ],
        "application/json",
    );
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _guard) =
        session_on(chat_protocol::Dialect::OpenAi, &url, &options);
    let (_, messages) = turn(&mut session, &options, &mut store, &url).await;
    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let marker = "Three identical misses";
    assert_eq!(requests[1].body.to_string().matches(marker).count(), 1);
    let hinted: Vec<_> = messages
        .iter()
        .filter(|m| m.content.as_deref().is_some_and(|s| s.contains(marker)))
        .map(|m| m.tool_call_id.as_deref())
        .collect();
    assert_eq!(hinted, [Some("c2")]);
}

#[tokio::test]
async fn batched_reads_keep_order_and_check_each_target() {
    use serde_json::json;
    let allowed = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    let denied = concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs");
    let calls = [("allow", allowed), ("deny", denied)].map(|(id, path)| {
        json!({
            "id":id, "type":"function",
            "function":{"name":"read_file","arguments":json!({"path":path}).to_string()}
        })
    });
    let reply = |message| json!({"choices":[{"message":message}]}).to_string();
    let (url, captured) = serve(
        vec![
            reply(json!({"role":"assistant","tool_calls":calls})),
            reply(json!({"role":"assistant","content":"done"})),
        ],
        "application/json",
    );
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _guard) =
        session_on(chat_protocol::Dialect::OpenAi, &url, &options);
    session.cwd = crate::launch_dir();
    session.permissions = vec![
        permissions::Rule::deny_read("**/src/lib.rs"),
        permissions::Rule::allow_read("**/Cargo.toml"),
        permissions::Rule::allow_tool("read_file"),
    ];
    let mut history = vec![ChatMessage::new(Role::SYSTEM, "test instructions")];
    let report = crate::turn::run_turn_with(
        &reqwest::Client::new(),
        &mut session,
        "",
        &options,
        &mut history,
        &mut 1,
        &mut store,
        &mut RecordingObserver::default(),
        &mut permissions::DenyApprover,
        &["read_file".into()],
        &CancelToken::default(),
        Some(crate::subagent::StepCounter::default()),
    )
    .await
    .unwrap();
    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert_eq!(report.steps, 1, "only the allowed read is executed");
    let summary = report
        .metrics
        .unwrap()
        .summary(&options, std::time::Duration::ZERO);
    assert!(summary.contains("completed requests: 2"), "{summary}");
    assert!(
        summary.contains("tool calls per reply: [2, 0]"),
        "{summary}"
    );
    assert!(summary.contains("notes 0; tool schemas "), "{summary}");
    assert!(summary.contains("(first 0 → last "), "{summary}");
    assert!(!summary.contains("test instructions"));

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let follow_up = requests[1].body["messages"].as_array().unwrap();
    let results: Vec<_> = follow_up.iter().filter(|m| m["role"] == "tool").collect();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["tool_call_id"], "allow");
    assert!(
        results[0]["content"]
            .as_str()
            .unwrap()
            .starts_with("[tool result: read_file]"),
        "{results:?}"
    );
    assert_eq!(results[1]["tool_call_id"], "deny");
    assert!(
        results[1]["content"]
            .as_str()
            .unwrap()
            .contains("permission denied")
    );
    let loaded = store.load_session(&session.id).unwrap();
    assert_eq!(
        loaded.messages.iter().filter(|m| m.role == "tool").count(),
        2
    );
}

// ---------------------------------------------------------------- Anthropic

/// The three things a Messages API request must get right, all of which a
/// translator gets wrong: the system prompt is a top-level field, tool results are
/// `tool_result` blocks in a **user** turn, and the credential is `x-api-key` with a
/// version header rather than a bearer token.
#[tokio::test]
async fn an_anthropic_turn_speaks_the_messages_protocol() {
    let tool_use = r#"{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"reading"},{"type":"tool_use","id":"toolu_01","name":"list_dir","input":{"path":"/tmp"}}],"stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":5}}"#;
    let done = r#"{"id":"msg_2","type":"message","role":"assistant","content":[{"type":"text","text":"there are files"}],"stop_reason":"end_turn","usage":{"input_tokens":20,"output_tokens":3}}"#;
    let (base_url, captured) = serve(
        vec![tool_use.to_string(), done.to_string()],
        "application/json",
    );

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Anthropic, &base_url, &options);
    let (report, messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert!(
        messages
            .iter()
            .any(|message| message.content.as_deref() == Some("there are files")),
        "the final answer must be in the transcript"
    );
    // The tool actually ran: `list_dir /tmp` produces a result row keyed to
    // `toolu_01`, which is the id the *provider* chose.
    let tool_row = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("a tool result row");
    assert_eq!(tool_row.tool_call_id.as_deref(), Some("toolu_01"));
    assert!(
        tool_row
            .content
            .as_deref()
            .unwrap_or_default()
            .starts_with("[tool result: list_dir]"),
        "{:?}",
        tool_row.content
    );

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2, "one request per tool round");
    for request in requests.iter() {
        // The endpoint, not `/chat/completions`.
        assert_eq!(request.path, "/messages", "{}", request.path);
        // `x-api-key` plus the required version, never `Authorization`.
        assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
        assert!(
            request.header("authorization").is_none(),
            "this API takes x-api-key, not a bearer token"
        );
        // `max_tokens` is required by the API, so omitting it is a 400.
        assert!(request.body["max_tokens"].is_number(), "{}", request.body);
        // The system prompt is hoisted: a `system` role in `messages` is rejected.
        let system = request.body["system"].as_str().unwrap();
        assert!(system.starts_with("sys\n\nTool selection"));
        assert_eq!(system.matches("Tool selection").count(), 1);
        assert!(
            request.body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .all(|message| message["role"] != serde_json::json!("system")),
            "no system role may appear in messages: {}",
            request.body["messages"]
        );
    }

    // The second request is the one that answers the tool call, which is where the
    // `tool_result`-inside-a-user-turn rule shows up.
    let follow_up = &requests[1].body["messages"].as_array().unwrap();
    let last = follow_up.last().expect("a final message");
    assert_eq!(last["role"], serde_json::json!("user"));
    let blocks = last["content"].as_array().expect("blocks");
    assert!(
        blocks
            .iter()
            .any(|block| block["type"] == serde_json::json!("tool_result")
                && block["tool_use_id"] == serde_json::json!("toolu_01")),
        "the call must be answered by a tool_result block: {blocks:?}"
    );
    // And the assistant turn that asked for it still carries `tool_use`, because
    // the API pairs the two by id.
    let assistant = follow_up
        .iter()
        .find(|message| message["role"] == serde_json::json!("assistant"))
        .expect("the assistant turn");
    assert!(
        assistant["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|block| block["type"] == serde_json::json!("tool_use")
                && block["id"] == serde_json::json!("toolu_01")),
        "{assistant}"
    );
}

/// Thinking is a token budget on this API, not a flag, and `max_tokens` must exceed
/// it — so a request that set only `"thinking": true` would be a 400.
#[tokio::test]
async fn an_anthropic_turn_asks_for_thinking_as_a_budget() {
    let done = r#"{"id":"m","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn"}"#;
    let (base_url, captured) = serve(vec![done.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false,"thinking":true}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Anthropic, &base_url, &options);
    turn(&mut session, &options, &mut store, &base_url).await;

    let requests = captured.lock().unwrap();
    let body = &requests[0].body;
    assert_eq!(body["thinking"]["type"], serde_json::json!("enabled"));
    let budget = body["thinking"]["budget_tokens"]
        .as_u64()
        .expect("a budget");
    let max = body["max_tokens"].as_u64().expect("max_tokens");
    assert!(
        budget < max,
        "the API rejects a thinking budget at or above max_tokens: {budget} vs {max}"
    );
}

/// A streamed Messages reply is block-oriented, so this pins the assembly end to
/// end: text and tool arguments arrive as different kinds of delta under the same
/// block index.
#[tokio::test]
async fn a_streamed_anthropic_turn_reassembles_a_tool_call() {
    let events = concat!(
        r#"data: {"type":"message_start","message":{"id":"m","usage":{"input_tokens":7,"output_tokens":0}}}"#,
        "\n\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        "\n\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"one moment"}}"#,
        "\n\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_9","name":"list_dir","input":{}}}"#,
        "\n\n",
        r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
        "\n\n",
        r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"/tmp\"}"}}"#,
        "\n\n",
        r#"data: {"type":"content_block_stop","index":1}"#,
        "\n\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":12}}"#,
        "\n\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    );
    let done = r#"{"id":"m2","type":"message","role":"assistant","content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"}"#;
    let (base_url, captured) = serve(
        vec![events.to_string(), done.to_string()],
        "text/event-stream",
    );

    let options = SessionOptions::from_json(r#"{"stream":true}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Anthropic, &base_url, &options);
    let (report, messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    let tool_row = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("the streamed call must have run");
    assert_eq!(tool_row.tool_call_id.as_deref(), Some("toolu_9"));
    assert!(
        tool_row
            .content
            .as_deref()
            .unwrap_or_default()
            .starts_with("[tool result: list_dir]"),
        "{:?}",
        tool_row.content
    );

    // The streamed text was persisted too, not just the tool call.
    assert!(
        messages.iter().any(|message| message.role == "assistant"
            && message.content.as_deref() == Some("one moment")),
        "the streamed text must be kept: {messages:?}"
    );
    // Both halves of the usage pair were reported and recorded: the prompt count
    // comes from `message_start` and the output count from `message_delta`, so
    // either one being dropped shows up here.
    let usage = store.usage_report(Some(&session.id)).unwrap_or_default();
    assert!(
        usage.input > 0,
        "the prompt count must be recorded: {usage:?}"
    );
    assert!(
        usage.output > 0,
        "the output count must be recorded: {usage:?}"
    );
    let _ = captured;
}

// ------------------------------------------------------------------- Gemini

/// The Gemini request shape: the model is in the **path**, the credential is
/// `x-goog-api-key`, the system prompt is `systemInstruction`, and every tool result
/// is a `functionResponse` part inside a `user` turn.
#[tokio::test]
async fn a_gemini_turn_speaks_the_generate_content_protocol() {
    let call = r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"list_dir","args":{"path":"/tmp"},"id":"fc_1"}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":4}}"#;
    let done = r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"there are files"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":22,"candidatesTokenCount":6}}"#;
    let (base_url, captured) = serve(vec![call.to_string(), done.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    let (report, messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert!(
        messages
            .iter()
            .any(|message| message.content.as_deref() == Some("there are files")),
        "the final answer must be in the transcript"
    );
    let tool_row = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("a tool result row");
    // The provider's own id is kept, because that is what correlates the result.
    assert_eq!(tool_row.tool_call_id.as_deref(), Some("fc_1"));

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        // The model is in the path, and the verb is on the model.
        assert_eq!(
            request.path, "/models/test-model:generateContent",
            "{}",
            request.path
        );
        assert!(
            request.header("authorization").is_none(),
            "this API takes x-goog-api-key"
        );
        // `systemInstruction`, not a system role.
        let system = request.body["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(system.starts_with("sys\n\nTool selection"));
        assert_eq!(system.matches("Tool selection").count(), 1);
        assert!(
            request.body["contents"]
                .as_array()
                .unwrap()
                .iter()
                .all(|content| content["role"] != serde_json::json!("system")),
            "only user and model are valid roles: {}",
            request.body["contents"]
        );
    }

    let follow_up = requests[1].body["contents"].as_array().unwrap();
    let last = follow_up.last().expect("a final content");
    // A tool result is a *user* turn here.
    assert_eq!(last["role"], serde_json::json!("user"));
    let response = last["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|part| part.get("functionResponse"))
        .expect("a functionResponse part");
    // The **name** is what answers a call in this API; a name-less response is
    // rejected even when the id matches.
    assert_eq!(response["name"], serde_json::json!("list_dir"));
    assert!(
        response["response"]["result"]
            .as_str()
            .unwrap_or_default()
            .starts_with("[tool result: list_dir]"),
        "{response}"
    );
}

/// A `functionCall` with no id gets a positional one, and the **same** id comes back
/// in the `functionResponse` on the next round — otherwise two parallel calls to one
/// function become indistinguishable.
#[tokio::test]
async fn a_gemini_call_without_an_id_keeps_its_positional_id_across_rounds() {
    let calls = r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"list_dir","args":{"path":"/tmp"}}},{"functionCall":{"name":"list_dir","args":{"path":"/"}}}]}}]}"#;
    let done = r#"{"candidates":[{"content":{"parts":[{"text":"ok"}]},"finishReason":"STOP"}]}"#;
    let (base_url, captured) = serve(
        vec![calls.to_string(), done.to_string()],
        "application/json",
    );

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    turn(&mut session, &options, &mut store, &base_url).await;

    let requests = captured.lock().unwrap();
    let responses: Vec<serde_json::Value> = requests[1].body["contents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|content| content["role"] == serde_json::json!("user"))
        .flat_map(|content| content["parts"].as_array().cloned().unwrap_or_default())
        .filter_map(|part| part.get("functionResponse").cloned())
        .collect();
    assert_eq!(
        responses.len(),
        2,
        "both calls must be answered: {responses:?}"
    );
}

/// Streaming here is whole chunks with `alt=sse`, so the query string is part of the
/// contract: without it the endpoint answers a JSON *array*, which cannot be decoded
/// incrementally.
#[tokio::test]
async fn a_streamed_gemini_turn_asks_for_alt_sse_and_assembles_parts() {
    let events = concat!(
        r#"data: {"candidates":[{"content":{"parts":[{"text":"one "}]}}]}"#,
        "\n\n",
        r#"data: {"candidates":[{"content":{"parts":[{"text":"moment"}]}}]}"#,
        "\n\n",
        r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"list_dir","args":{"path":"/tmp"},"id":"fc_7"}}]}}]}"#,
        "\n\n",
        r#"data: {"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":3}}"#,
        "\n\n",
    );
    let done = r#"{"candidates":[{"content":{"parts":[{"text":"done"}]},"finishReason":"STOP"}]}"#;
    let (base_url, captured) = serve(
        vec![events.to_string(), done.to_string()],
        "text/event-stream",
    );

    let options = SessionOptions::from_json(r#"{"stream":true}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    let (report, messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    let requests = captured.lock().unwrap();
    assert!(
        requests[0].path.contains(":streamGenerateContent"),
        "{}",
        requests[0].path
    );
    assert!(
        requests[0].path.contains("alt=sse"),
        "without alt=sse the reply is a JSON array: {}",
        requests[0].path
    );
    drop(requests);

    let tool_row = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("the streamed call must have run");
    assert_eq!(tool_row.tool_call_id.as_deref(), Some("fc_7"));
    assert!(
        messages.iter().any(|message| message.role == "assistant"
            && message.content.as_deref() == Some("one moment")),
        "the streamed text must be kept: {messages:?}"
    );
}

/// The tool declarations are the one thing that fails on *every* tool if it is
/// forwarded verbatim: JSON Schema's lowercase `type` and `additionalProperties` are
/// both rejected by this API's `Schema` vocabulary.
#[tokio::test]
async fn a_gemini_turn_translates_the_tool_declarations() {
    let done = r#"{"candidates":[{"content":{"parts":[{"text":"ok"}]},"finishReason":"STOP"}]}"#;
    let (base_url, captured) = serve(vec![done.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    turn(&mut session, &options, &mut store, &base_url).await;

    let requests = captured.lock().unwrap();
    let declarations = requests[0].body["tools"][0]["functionDeclarations"]
        .as_array()
        .expect("functionDeclarations");
    assert!(!declarations.is_empty(), "the tools must be offered");
    let read_file = declarations
        .iter()
        .find(|declaration| declaration["name"] == serde_json::json!("read_file"))
        .expect("read_file must be declared");
    let schema = &read_file["parameters"];
    assert_eq!(schema["type"], serde_json::json!("OBJECT"));
    assert_eq!(
        schema["properties"]["path"]["type"],
        serde_json::json!("STRING")
    );
    assert!(
        schema.get("additionalProperties").is_none(),
        "this API has no such field and rejects the whole declaration: {schema}"
    );
}

/// A reply with no candidate is a prompt block, which is a real answer the user has
/// to see — not an empty reply the tool loop presents as "(no content)".
#[tokio::test]
async fn a_blocked_gemini_prompt_is_reported_as_a_failure() {
    let blocked = r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#;
    let (base_url, _captured) = serve(vec![blocked.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    let (report, _messages) = turn(&mut session, &options, &mut store, &base_url).await;
    let failure = report.failure.expect("a blocked prompt must be reported");
    assert!(failure.contains("SAFETY"), "{failure}");
}

// ---------------------------------------------------------------- Responses

/// The Responses API shape, all of which a naive "chat, renamed" translation gets
/// wrong: the system prompt is `instructions`, a tool call is a `function_call`
/// item answered by a `function_call_output` item correlated by `call_id`, the
/// declarations are flat, and text comes back in `output[]`.
#[tokio::test]
async fn a_responses_turn_speaks_the_responses_protocol() {
    let call = r#"{"id":"resp_1","output":[{"type":"function_call","id":"fc_item","call_id":"call_a","name":"list_dir","arguments":"{\"path\":\"/tmp\"}"}],"usage":{"input_tokens":12,"output_tokens":6}}"#;
    let done = r#"{"id":"resp_2","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"there are files"}]}],"usage":{"input_tokens":30,"output_tokens":4}}"#;
    let (base_url, captured) = serve(vec![call.to_string(), done.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Responses, &base_url, &options);
    let (report, messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert!(
        messages
            .iter()
            .any(|message| message.content.as_deref() == Some("there are files")),
        "the final answer must be in the transcript"
    );
    let tool_row = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("a tool result row");
    // The provider's `call_id` is what the result must be keyed by.
    assert_eq!(tool_row.tool_call_id.as_deref(), Some("call_a"));

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert_eq!(request.path, "/responses", "{}", request.path);
        // The system prompt is `instructions`, never a message in `input`.
        let instructions = request.body["instructions"].as_str().unwrap();
        assert!(instructions.starts_with("sys\n\nTool selection"));
        // Tools are flat, not wrapped in a `function` object.
        let tool = &request.body["tools"][0];
        assert_eq!(tool["type"], "function");
        assert!(tool["name"].is_string(), "{tool}");
        assert!(tool.get("function").is_none(), "{tool}");
    }

    // The tool result travels as a `function_call_output` item, keyed by call_id.
    let follow_up = requests[1].body["input"].as_array().unwrap();
    let output = follow_up
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .expect("a function_call_output item");
    assert_eq!(output["call_id"], "call_a");
    assert!(
        output["output"]
            .as_str()
            .unwrap_or_default()
            .starts_with("[tool result: list_dir]"),
        "{output}"
    );
}

/// A streamed reply is a run of named events, and a tool call is announced,
/// streamed as argument fragments, then closed by an item that is authoritative.
#[tokio::test]
async fn a_streamed_responses_turn_reassembles_text_and_a_tool_call() {
    let events = concat!(
        r#"data: {"type":"response.created"}"#,
        "\n\n",
        r#"data: {"type":"response.output_text.delta","item_id":"m","delta":"one "}"#,
        "\n\n",
        r#"data: {"type":"response.output_text.delta","item_id":"m","delta":"moment"}"#,
        "\n\n",
        r#"data: {"type":"response.output_item.added","item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"list_dir","arguments":""}}"#,
        "\n\n",
        r#"data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"path\":"}"#,
        "\n\n",
        r#"data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"\"/tmp\"}"}"#,
        "\n\n",
        r#"data: {"type":"response.output_item.done","item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"list_dir","arguments":"{\"path\":\"/tmp\"}"}}"#,
        "\n\n",
        r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":9,"output_tokens":5}}}"#,
        "\n\n",
    );
    let done = r#"{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}]}"#;
    let (base_url, _captured) = serve(
        vec![events.to_string(), done.to_string()],
        "text/event-stream",
    );

    let options = SessionOptions::from_json(r#"{"stream":true}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Responses, &base_url, &options);
    let (report, messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    let tool_row = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("the streamed call must have run");
    assert_eq!(tool_row.tool_call_id.as_deref(), Some("call_1"));
    assert!(
        messages.iter().any(|message| message.role == "assistant"
            && message.content.as_deref() == Some("one moment")),
        "the streamed text must be kept: {messages:?}"
    );
}

/// The error a retired chat endpoint returns must be recognised, and a `400` that
/// names something else must not be — otherwise a bad model name switches dialect
/// and reports a second, unrelated failure.
#[test]
fn a_disabled_chat_endpoint_is_recognised_and_nothing_else_is() {
    use crate::retry::Failure;
    let disabled = Failure::from_status(
        reqwest::StatusCode::BAD_REQUEST,
        r#"{"error":{"code":"chat_completions_disabled","message":"本站已停用 /v1/chat/completions 接口，请改用 /v1/responses"}}"#
            .to_string(),
        None,
    );
    assert!(crate::dialect::chat_completions_disabled(&disabled));

    // A removed route, which some gateways answer instead of a body.
    let not_found = Failure::from_status(
        reqwest::StatusCode::NOT_FOUND,
        "<html>404 Not Found: /v1/chat/completions</html>".to_string(),
        None,
    );
    assert!(crate::dialect::chat_completions_disabled(&not_found));

    // jarvis.ai: `404 unsupported_endpoint`, with the reason only in the prose.
    let unsupported_endpoint = Failure::from_status(
        reqwest::StatusCode::NOT_FOUND,
        r#"{"error":{"message":"本站只支持 Responses 接口（Codex CLI / Codex Desktop），不支持 Chat Completions。请在 ~/.codex/config.toml 的 provider 里设置 base_url = \"https://jarvisai.to/v1\"、wire_api = \"responses\"。This service only supports the Responses API (wire_api = \"responses\").","type":"invalid_request_error","code":"unsupported_endpoint"}}"#
            .to_string(),
        None,
    );
    assert!(crate::dialect::chat_completions_disabled(
        &unsupported_endpoint
    ));

    // An unrelated 404 that happens to say "unsupported" is not a retired route.
    let unrelated_404 = Failure::from_status(
        reqwest::StatusCode::NOT_FOUND,
        r#"{"error":{"code":"unsupported_endpoint","message":"model not found"}}"#.to_string(),
        None,
    );
    assert!(!crate::dialect::chat_completions_disabled(&unrelated_404));

    // A plain bad request stays a bad request.
    let other = Failure::from_status(
        reqwest::StatusCode::BAD_REQUEST,
        r#"{"error":{"message":"model not found"}}"#.to_string(),
        None,
    );
    assert!(!crate::dialect::chat_completions_disabled(&other));
    assert!(!crate::dialect::chat_completions_disabled(
        &Failure::RateLimited {
            body: String::new(),
            wait: None,
        }
    ));
}

/// The turn switches a session that met a retired `/chat/completions` to the
/// Responses dialect and persists it, so the very next request goes to
/// `/responses` and a resume keeps the endpoint that works.
#[tokio::test]
async fn a_retired_chat_endpoint_switches_the_turn_to_responses() {
    let refusal = r#"{"error":{"code":"chat_completions_disabled","message":"use /v1/responses"}}"#;
    let ok = r#"{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"switched"}]}]}"#;
    let (base_url, captured) = serve_statuses(
        vec![
            ("400 Bad Request", refusal.to_string()),
            ("200 OK", ok.to_string()),
        ],
        "application/json",
    );

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::OpenAi, &base_url, &options);
    let (report, _messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    // Persisted: a resumed session would otherwise re-send the same 400.
    let reloaded = store.load_session(&session.id).unwrap();
    assert_eq!(reloaded.session.dialect, "responses");

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/chat/completions");
    assert_eq!(requests[1].path, "/responses");
}

/// A `404 unsupported_endpoint` refusal whose prose names the Responses API also
/// switches the session to `/responses` and persists it, like the `400` spelling.
#[tokio::test]
async fn an_unsupported_endpoint_404_switches_the_turn_to_responses() {
    let refusal = r#"{"error":{"message":"This service only supports the Responses API (wire_api = \"responses\").","type":"invalid_request_error","code":"unsupported_endpoint"}}"#;
    let ok = r#"{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"switched"}]}]}"#;
    let (base_url, captured) = serve_statuses(
        vec![
            ("404 Not Found", refusal.to_string()),
            ("200 OK", ok.to_string()),
        ],
        "application/json",
    );

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::OpenAi, &base_url, &options);
    let (report, _messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    let reloaded = store.load_session(&session.id).unwrap();
    assert_eq!(reloaded.session.dialect, "responses");

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/chat/completions");
    assert_eq!(requests[1].path, "/responses");
}

// -------------------------------------------------------------- dispatch

/// The dialect is a stored value, not a guess: a session created as OpenAI must keep
/// talking `/chat/completions` even when its base URL looks like something else, and
/// vice versa. This is the resume case, where re-inferring would silently change the
/// protocol of a conversation that was working.
#[tokio::test]
async fn the_stored_dialect_decides_the_endpoint_not_the_url() {
    let done =
        r#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;
    let (base_url, captured) = serve(vec![done.to_string()], "application/json");

    // The URL is a loopback address and says nothing; only the row does.
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::OpenAi, &base_url, &options);
    turn(&mut session, &options, &mut store, &base_url).await;

    let requests = captured.lock().unwrap();
    assert_eq!(requests[0].path, "/chat/completions");
    // And the historical body shape is preserved byte for byte for a text-only
    // history: `content` is a string, not a parts array.
    assert_eq!(
        requests[0].body["messages"][1]["content"],
        serde_json::json!("go")
    );
}

// -------------------------------------------------------------- one-shot

/// The one-shot `complete` path (an agent's generated system prompt) must speak the
/// session's dialect. It is easy to forget: it builds its own request rather than
/// going through `run_turn`, so before the dialects existed it hardcoded
/// `/chat/completions` — which on an Anthropic session is a 404 that reads as an
/// outage, in the middle of `/agents add`.
#[tokio::test]
async fn a_one_shot_completion_speaks_the_sessions_dialect() {
    let anthropic_reply = r#"{"id":"m","type":"message","role":"assistant","content":[{"type":"text","text":"You are a reviewer."}],"stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":4}}"#;
    let (base_url, captured) = serve(vec![anthropic_reply.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, session, _cleanup) =
        session_on(chat_protocol::Dialect::Anthropic, &base_url, &options);
    let _ = &mut store;

    let mut usage = None;
    let text = crate::complete(
        &reqwest::Client::new(),
        &session,
        "",
        &[ChatMessage::new(Role::USER, "write a prompt")],
        None,
        &CancelToken::default(),
        &mut usage,
    )
    .await
    .expect("the reply parses in this dialect");
    assert_eq!(text, "You are a reviewer.");
    // The counts come from `input_tokens`/`output_tokens`, not the OpenAI names.
    let usage = usage.expect("usage is reported");
    assert_eq!(usage.input, 5);
    assert_eq!(usage.output, 4);

    let requests = captured.lock().unwrap();
    assert_eq!(requests[0].path, "/messages");
    assert_eq!(requests[0].header("anthropic-version"), Some("2023-06-01"));
    // Streamed even though the session's stored option says otherwise: a relay may
    // refuse a non-streamed body, and a one-shot has no user to retry it.
    assert_eq!(requests[0].body["stream"], true, "{}", requests[0].body);
    // No tools are offered: this is the one-shot path, and a `tools` array here
    // would invite a reply the caller cannot answer.
    assert!(
        requests[0].body.get("tools").is_none(),
        "{}",
        requests[0].body
    );
}

/// A one-shot must ask for a stream and put the deltas back together. It used to ask
/// for one body, which a growing number of relays refuse outright — one answers
/// `400 {"type":"upstream_error"}` with no field to correct — and a background
/// summarization has nobody to ask for a retry.
#[tokio::test]
async fn a_one_shot_streams_and_reassembles_the_reply() {
    let events = concat!(
        r#"data: {"choices":[{"delta":{"content":"one "}}]}"#,
        "\n\n",
        r#"data: {"choices":[{"delta":{"content":"line"}}]}"#,
        "\n\n",
        r#"data: {"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":2}}"#,
        "\n\n",
    );
    let (base_url, captured) = serve(vec![events.to_string()], "text/event-stream");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, session, _cleanup) =
        session_on(chat_protocol::Dialect::OpenAi, &base_url, &options);
    let _ = &mut store;

    let mut usage = None;
    let text = crate::complete(
        &reqwest::Client::new(),
        &session,
        "",
        &[ChatMessage::new(Role::USER, "summarize")],
        None,
        &CancelToken::default(),
        &mut usage,
    )
    .await
    .expect("the streamed reply parses");
    assert_eq!(text, "one line");
    assert_eq!(usage.map(|usage| usage.output), Some(2));

    let requests = captured.lock().unwrap();
    assert_eq!(requests[0].path, "/chat/completions");
    assert_eq!(requests[0].body["stream"], true, "{}", requests[0].body);
    assert!(
        requests[0].body.get("tools").is_none(),
        "{}",
        requests[0].body
    );
}

/// Compaction (`/compact`, `/dream`, `/memorize`) posts to OpenAI's Responses API,
/// which neither other provider has. Posting there anyway would produce a 404 that
/// reads as "the provider is down" rather than "that endpoint does not exist", so the
/// path falls back to the dialect's own tool-less chat shape.
#[tokio::test]
async fn compaction_uses_the_dialects_own_endpoint_when_there_is_no_responses_api() {
    let gemini_reply = r#"{"candidates":[{"content":{"parts":[{"text":"the summary"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":40,"candidatesTokenCount":6}}"#;
    let (base_url, captured) = serve(vec![gemini_reply.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    let _ = &mut store;

    let mut usage = None;
    let text = crate::complete_responses(
        &reqwest::Client::new(),
        &session,
        "",
        "summarize this conversation",
        &mut usage,
    )
    .await
    .expect("the fallback reply parses");
    assert_eq!(text, "the summary");
    assert_eq!(usage.map(|usage| usage.input), Some(40));

    let requests = captured.lock().unwrap();
    // The dialect's streamed endpoint, *not* `/responses`. Streaming is not
    // cosmetic: a relay may refuse a non-streamed body, and this path has no user.
    assert!(
        requests[0].path.contains(":streamGenerateContent"),
        "{}",
        requests[0].path
    );
    assert!(
        requests[0].path.contains("alt=sse"),
        "a streamed Gemini reply is only streamed with alt=sse: {}",
        requests[0].path
    );
    assert!(
        !requests[0].path.contains("/responses"),
        "this provider has no Responses API: {}",
        requests[0].path
    );
    // The prompt travels as one user content, which is what a tool-less one-shot is.
    assert_eq!(
        requests[0].body["contents"][0]["parts"][0]["text"],
        serde_json::json!("summarize this conversation")
    );
}

// ------------------------------------------------------- structured output

/// A schema-carrying Gemini one-shot must declare `responseMimeType` **and**
/// `responseSchema`, and the schema must already be in this API's vocabulary:
/// capitalised type names, no `additionalProperties`. A lowercase `object` here is
/// the same 400 the tool declarations hit.
#[tokio::test]
async fn a_gemini_one_shot_declares_the_response_schema() {
    let gemini_reply = r#"{"candidates":[{"content":{"parts":[{"text":"{\"verdicts\":[]}"}]},"finishReason":"STOP"}]}"#;
    let (base_url, captured) = serve(vec![gemini_reply.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    let _ = &mut store;

    let format = chat_protocol::ResponseFormat::lenient(
        "verdicts",
        serde_json::json!({
            "type": "object",
            "properties": {"verdicts": {"type": "array", "items": {"type": "string"}}},
            "required": ["verdicts"]
        }),
    );
    let mut usage = None;
    let text = crate::complete(
        &reqwest::Client::new(),
        &session,
        "",
        &[ChatMessage::new(Role::USER, "curate")],
        Some(&format),
        &CancelToken::default(),
        &mut usage,
    )
    .await
    .expect("the reply parses");
    assert_eq!(text, r#"{"verdicts":[]}"#);

    let requests = captured.lock().unwrap();
    let config = &requests[0].body["generationConfig"];
    assert_eq!(config["responseMimeType"], "application/json");
    assert_eq!(config["responseSchema"]["type"], "OBJECT");
    assert_eq!(
        config["responseSchema"]["properties"]["verdicts"]["type"],
        "ARRAY"
    );
    assert!(
        config["responseSchema"]
            .get("additionalProperties")
            .is_none(),
        "this vocabulary has no such field: {config}"
    );
}

/// An endpoint that does not know `response_format` is retried **once** without it
/// instead of failing the pass.
///
/// This is the case that makes the feature safe to adopt: an OpenAI-compatible
/// gateway, an older model, or a proxy may reject the field while everything else
/// works. `/dream` parses a fenced JSON answer already, so the degraded request
/// produces a usable answer; failing instead would make the feature depend on the
/// endpoint.
#[tokio::test]
async fn a_rejected_schema_is_retried_once_without_it() {
    let refusal = r#"{"error":{"message":"response_format: Extra inputs are not permitted","type":"invalid_request_error"}}"#;
    let ok = r#"{"output_text":"{\"verdicts\":[{\"note\":\"1\",\"action\":\"discard\",\"reason\":\"noise\"}]}"}"#;
    // A real refusal is a `400`, not a `200` with an error body — the status is what
    // says the request was rejected rather than answered.
    let (base_url, captured) = serve_statuses(
        vec![
            ("400 Bad Request", refusal.to_string()),
            ("200 OK", ok.to_string()),
        ],
        "application/json",
    );

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, session, _cleanup) =
        session_on(chat_protocol::Dialect::OpenAi, &base_url, &options);
    let _ = &mut store;

    let format = chat_protocol::ResponseFormat::lenient(
        "verdicts",
        serde_json::json!({"type": "object", "properties": {}}),
    );
    let mut usage = None;
    let text = crate::complete_responses_as(
        &reqwest::Client::new(),
        &session,
        "",
        "curate",
        Some(&format),
        &mut usage,
    )
    .await
    .expect("the second attempt is the answer");
    assert!(text.contains("discard"), "{text}");

    let requests = captured.lock().unwrap();
    // Two requests: the schema was sent, refused, and then dropped.
    assert_eq!(requests[0].path, "/responses");
    assert_eq!(requests[0].body["stream"], true, "{}", requests[0].body);
    assert!(
        requests[0].body.get("text").is_some(),
        "{}",
        requests[0].body
    );
    assert_eq!(requests[1].path, "/responses");
    assert!(
        requests[1].body.get("text").is_none(),
        "the retry must not send the field that was refused: {}",
        requests[1].body
    );
}

/// A `400` that has nothing to do with the schema must **not** be retried: the
/// second request would fail identically and the user would wait twice as long for
/// the same error.
#[tokio::test]
async fn a_bad_request_unrelated_to_the_schema_is_not_retried() {
    let refusal = r#"{"error":{"message":"model not found","type":"invalid_request_error"}}"#;
    let (base_url, captured) = serve_statuses(
        vec![("400 Bad Request", refusal.to_string())],
        "application/json",
    );

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, session, _cleanup) =
        session_on(chat_protocol::Dialect::OpenAi, &base_url, &options);
    let _ = &mut store;

    let format = chat_protocol::ResponseFormat::lenient(
        "verdicts",
        serde_json::json!({"type": "object", "properties": {}}),
    );
    let mut usage = None;
    let error = crate::complete_responses_as(
        &reqwest::Client::new(),
        &session,
        "",
        "curate",
        Some(&format),
        &mut usage,
    )
    .await
    .expect_err("a wrong model name is not recoverable by dropping the schema");
    assert!(error.to_string().contains("model not found"), "{error}");

    assert_eq!(
        captured.lock().unwrap().len(),
        1,
        "an unrelated 400 must cost exactly one request"
    );
}
