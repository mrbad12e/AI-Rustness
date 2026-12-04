//! Unit tests for cancellation at tool boundaries.
//!
//! The behavioural test drives a real `run_turn` against a loopback HTTP server
//! that replays one assistant message asking for several tool calls. That is the
//! only way to pin the property this step exists for: after a cancellation, no
//! tool call in the batch is left unanswered in the store.

use super::*;

/// Removes the scratch database (and its WAL sidecars) when the test ends.
struct ScratchDb(std::path::PathBuf);

impl Drop for ScratchDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        for suffix in ["-wal", "-shm"] {
            let mut path = self.0.clone().into_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(std::path::PathBuf::from(path));
        }
    }
}

#[test]
fn default_token_is_not_cancelled() {
    let token = CancelToken::default();
    assert!(!token.is_cancelled());
}

#[test]
fn cancel_is_visible_to_a_clone() {
    let token = CancelToken::default();
    let clone = token.clone();
    token.cancel();
    assert!(clone.is_cancelled());
    assert!(token.is_cancelled());
}

#[test]
fn reset_clears_cancellation() {
    let token = CancelToken::default();
    token.cancel();
    assert!(token.is_cancelled());
    token.reset();
    assert!(!token.is_cancelled());
}

#[test]
fn a_cancelled_tool_call_has_one_fixed_shape() {
    // The string the model reads for a call that never ran. Pinned literally:
    // the model is told what happened, and `[tool error: …]` is the prefix it
    // already understands.
    assert_eq!(
        crate::turn::cancellation_result("read_file"),
        "[tool error: read_file] cancelled before this tool ran"
    );
}

/// Serves one chat-completions response, then whatever else comes.
///
/// Returns the base URL to hand to `run_turn`.
fn serve_one_tool_round(tool_calls: &str) -> String {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let body = format!(
        r#"{{"choices":[{{"message":{{"role":"assistant","content":null,"tool_calls":{tool_calls}}},"finish_reason":"tool_calls"}}]}}"#
    );
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buffer = [0u8; 8192];
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    // Drain the body so reqwest does not see a reset mid-write.
                    let _ = String::from_utf8_lossy(&buffer[..read]);
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    // One response is enough: a cancelled turn must not ask again.
                    return;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return,
            }
        }
    });
    format!("http://{address}")
}

/// Cancels the shared token the first time the turn reports a tool call.
///
/// That is what the TUI's event loop does concurrently when Esc arrives: the
/// tool already running is NOT interrupted, and the rest of the batch must be
/// answered without running.
struct CancelOnFirstTool {
    token: CancelToken,
    seen: usize,
}

impl chat_protocol::ChatObserver for CancelOnFirstTool {
    fn tool_call(&mut self, _name: &str, _arguments: &str) {
        if self.seen == 0 {
            self.token.cancel();
        }
        self.seen += 1;
    }
}

#[tokio::test]
async fn a_cancelled_batch_leaves_no_unanswered_tool_call() {
    // Three tool calls in one assistant message. The token is cancelled by the
    // observer as the first tool starts, which is the "Esc while a tool runs"
    // case: the first call finishes (it cannot be interrupted), and the other
    // two must be answered without ever running. Every call needs a persisted
    // result row — an unanswered tool call is the half-written state this
    // cancellation exists to prevent.
    let calls = r#"[
        {"id":"c1","type":"function","function":{"name":"list_dir","arguments":"{\"path\":\"/tmp\"}"}},
        {"id":"c2","type":"function","function":{"name":"list_dir","arguments":"{\"path\":\"/\"}"}},
        {"id":"c3","type":"function","function":{"name":"grep","arguments":"{\"pattern\":\"x\"}"}}
    ]"#;
    let base_url = serve_one_tool_round(calls);

    // `Store::open_in_memory` is `#[cfg(test)]` inside the `store` crate, so it
    // is not visible here; a scratch file is the portable equivalent.
    let db = std::env::temp_dir().join(format!(
        "chat-cancel-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let mut store = store::Store::open(&db).unwrap();
    let _cleanup = ScratchDb(db);

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let mut session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: &base_url,
            model: "test-model",
            cwd: "/tmp",
            system_prompt: "sys",
            options_json: &options.to_json(),
            context_window: 0,
            // An empty rule list means unrestricted, which keeps this test
            // about cancellation rather than about the permission policy.
            permissions: &[],
            ..store::NewSession::default()
        })
        .unwrap();

    let mut history = vec![ChatMessage {
        role: "user".to_string(),
        content: Some("go".to_string()),
        tool_call_id: None,
        tool_calls: None,
    }];
    let mut next_seq = 1;

    let cancel = CancelToken::default();
    let mut observer = CancelOnFirstTool {
        token: cancel.clone(),
        seen: 0,
    };
    let mut approver = permissions::DenyApprover;
    let report = run_turn(
        &reqwest::Client::new(),
        &mut session,
        "",
        &options,
        &mut history,
        &mut next_seq,
        &mut store,
        &mut observer,
        &mut approver,
        &Steering::default(),
        &cancel,
    )
    .await
    .expect("a cancelled turn is not an error");

    assert!(report.cancelled, "the report must say the turn was cancelled");
    assert_eq!(observer.seen, 1, "only the first tool call may start");

    // The persisted transcript: the assistant row's three calls each answered.
    let loaded = store.load_session(&session.id).unwrap();
    let tool_rows: Vec<_> = loaded
        .messages
        .iter()
        .filter(|message| message.role == "tool")
        .collect();
    let answered: Vec<&str> = tool_rows
        .iter()
        .filter_map(|message| message.tool_call_id.as_deref())
        .collect();
    for id in ["c1", "c2", "c3"] {
        assert!(
            answered.contains(&id),
            "tool call {id} has no result row: {answered:?}"
        );
    }

    let content_of = |id: &str| -> String {
        tool_rows
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some(id))
            .and_then(|message| message.content.clone())
            .unwrap_or_default()
    };

    // c1 was already running: it completed, and says so rather than pretending
    // the turn stopped before it.
    let first = content_of("c1");
    assert!(
        first.starts_with("[tool result: list_dir]"),
        "the first call must actually have run: {first:?}"
    );
    assert!(
        first.contains("[cancelled: the user stopped the turn"),
        "the completed call must be flagged: {first:?}"
    );

    // c2 and c3 never ran, and say why instead of carrying empty output.
    for id in ["c2", "c3"] {
        let content = content_of(id);
        assert!(
            content.contains("cancelled before this tool ran"),
            "{id} must explain its cancellation: {content:?}"
        );
    }

    // No repair rows were needed: `load_session` invents those, and their
    // presence would mean this test's premise (a complete round) had failed.
    assert!(
        !tool_rows.iter().any(|message| {
            message
                .content
                .as_deref()
                .unwrap_or_default()
                .contains("interrupted before the tool result was saved")
        }),
        "the round must be complete, not repaired"
    );
}
