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

/// Removes a scratch *directory* when the test ends.
///
/// Distinct from [`ScratchDb`], which removes files: a directory needs
/// `remove_dir_all`, and reusing the file guard silently left the tree behind
/// (AGENTS.md requires every temp directory to be deleted on drop).
struct ScratchDir(std::path::PathBuf);

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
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

#[test]
fn a_denial_says_it_cannot_be_retried() {
    // The old text was "permission denied: bash ls", which reads like a
    // transient error. A model retried it four times in three seconds and the
    // burst tripped the provider's rate limit. The wording must now make it
    // unambiguous that the decision is final, because one retry is one paid
    // request.
    let text = crate::turn::denied_result(
        "read_file",
        "permission denied: read /etc/shadow",
        crate::turn::DenialCause::Target,
    );
    assert!(text.starts_with("[tool error: read_file] permission denied"), "{text}");
    assert!(
        text.contains("not a transient failure"),
        "must not look transient: {text}"
    );
    assert!(text.contains("cannot succeed"), "{text}");
    // The reason survives, so the user and the model both still know what was
    // refused.
    assert!(text.contains("/etc/shadow"), "{text}");
}

#[test]
fn a_denied_bash_call_names_the_file_tools_instead() {
    // When the `bash` tool itself is what was refused, nothing about the shell
    // works, and the model has to be told what does.
    let text = crate::turn::denied_result(
        "bash",
        "permission denied: tool bash",
        crate::turn::DenialCause::Tool,
    );
    for tool in ["read_file", "read_lines", "grep", "list_dir", "find_files"] {
        assert!(text.contains(tool), "missing {tool}: {text}");
    }
    assert!(text.contains("Shell commands are denied"), "{text}");
    // Only `bash` gets this note; a denied `write_file` must not be told to use
    // `read_file`.
    let other = crate::turn::denied_result(
        "write_file",
        "permission denied: write /x",
        crate::turn::DenialCause::Target,
    );
    assert!(!other.contains("Shell commands"), "{other}");
}

#[test]
fn a_denied_program_does_not_claim_the_whole_shell_is_gone() {
    // Regression: `bash ls` was answered with "Shell commands are denied in this
    // session" while `cd`, `echo`, `cargo` and `python3` worked in that very
    // session. A live agent believed the shell was unavailable and tried to read
    // files with `list_dir`, which was also denied. Naming the program is the
    // only wording that lets the model pick a different program instead of
    // abandoning the shell.
    let denied = vec!["ls".to_string()];
    let text = crate::turn::denied_result(
        "bash",
        "permission denied: command ls",
        crate::turn::DenialCause::Programs(&denied),
    );
    assert!(text.contains("only these programs are denied"), "{text}");
    assert!(text.contains("ls"), "{text}");
    // The false claim that started this.
    assert!(!text.contains("Shell commands are denied"), "{text}");
    // Still final, still names a way forward.
    assert!(text.contains("not a transient failure"), "{text}");
    assert!(text.contains("read_file"), "{text}");
}

#[test]
fn a_repeated_denial_is_worded_differently_from_the_first() {
    // The first refusal explains the policy; a repeat only needs to say "I
    // already told you". Both are final, but the repeat is the one that used to
    // cost a request per loop.
    let denied = vec!["ls".to_string()];
    let first = crate::turn::denied_result(
        "bash",
        "permission denied: command ls",
        crate::turn::DenialCause::Programs(&denied),
    );
    let repeat = crate::turn::refused_result("bash", "already refused this turn");
    assert!(repeat.contains("already refused this turn"), "{repeat}");
    assert!(repeat.contains("not a transient failure"), "{repeat}");
    assert_ne!(first, repeat);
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

/// Serves one `429 Too Many Requests` reply to every request, forever.
///
/// The body is deliberately the provider's own wording so the test can assert
/// that the *provider's* message survives the trip into the report, not just a
/// generic "request failed". The accept loop's deadline must comfortably
/// outlast the retry budget (5 attempts over ~15s), or the server dies mid-retry
/// and the test observes a connection error instead of the 429 it is about.
fn serve_rate_limit() -> String {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let body = r#"{"error":{"message":"Too Many Requests","type":"rate_limit_error"}}"#;
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buffer = [0u8; 8192];
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    let _ = String::from_utf8_lossy(&buffer[..read]);
                    let _ = write!(
                        stream,
                        "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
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

/// A failed model request must come back as `Ok` *carrying the reason*.
///
/// This is the regression: the loop breaks out of `'tool_round` on a provider
/// error and used to return `Ok(TurnReport { steps, cancelled })` with the cause
/// dropped on the floor — it survived only as an observer warning, which is not
/// persisted. A delegation then reported "the sub-agent produced no final
/// message" for a rate limit, a crash and an ignored prompt alike, which is
/// impossible to diagnose. `TurnReport::failure` is where the reason lives now.
#[tokio::test]
async fn a_failed_request_is_an_ok_turn_that_says_why() {
    let base_url = serve_rate_limit();

    let db = std::env::temp_dir().join(format!(
        "chat-rate-limit-{}-{}.db",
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
    let mut observer = RecordingObserver::default();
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
    .expect("a failed model request is not a turn-level error");

    assert!(!report.cancelled, "this was a failure, not a cancellation");
    assert_eq!(report.steps, 0, "no tool call could have run");
    let failure = report
        .failure
        .as_deref()
        .expect("the reason must survive the turn");
    assert!(
        failure.contains("429"),
        "the status must be reported: {failure:?}"
    );
    assert!(
        failure.contains("Too Many Requests"),
        "the provider's own message must survive: {failure:?}"
    );
}

/// A wide retry budget must not defeat Esc.
///
/// The turn only checks the cancel token at tool boundaries, which a wait between
/// attempts never reaches — so without an interruptible wait, a provider's 15s
/// `Retry-After` (or a deliberately widened budget) would leave the user watching
/// a frozen screen. The wait is cut short instead of being followed by a check.
#[tokio::test]
async fn a_cancel_interrupts_the_wait_between_attempts() {
    use std::time::{Duration, Instant};

    let base_url = serve_rate_limit();

    let db = std::env::temp_dir().join(format!(
        "chat-cancel-wait-{}-{}.db",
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
    // Cancel while the first backoff (1s) is in flight.
    let requester = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        requester.cancel();
    });

    let mut observer = RecordingObserver::default();
    let mut approver = permissions::DenyApprover;
    let started = Instant::now();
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
    .expect("a stopped turn is not a turn-level error");
    let elapsed = started.elapsed();

    // The full budget is 5 attempts over ~15s. Anything approaching that would
    // mean the wait, not the cancel, decided when the turn ended.
    assert!(
        elapsed < Duration::from_secs(5),
        "the wait must be interrupted, took {elapsed:?}"
    );
    let failure = report
        .failure
        .as_deref()
        .expect("the reason must survive the turn");
    assert!(
        failure.contains("cancelled by the user while waiting to retry"),
        "an interrupted wait must say so rather than looking like a provider error: {failure:?}"
    );
}

/// Collects the error strings the turn reports, so the test can also pin that
/// the user still sees the failure on screen.
#[derive(Default)]
struct RecordingObserver {
    errors: Vec<String>,
    /// The advice lines. A failure the user can act on is worth more than the
    /// status code alone, so the test asserts the turn actually emitted them.
    warnings: Vec<String>,
}

impl chat_protocol::ChatObserver for RecordingObserver {
    fn error(&mut self, text: &str) {
        self.errors.push(text.to_string());
    }

    fn warning(&mut self, text: &str) {
        self.warnings.push(text.to_string());
    }
}

/// Serves `429` for the first `fails` requests, then one good response.
///
/// Returns the base URL and a counter of requests actually received, so a test
/// can assert the retry happened rather than inferring it from the timing.
fn serve_then_succeed(fails: usize, retry_after: Option<&str>) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    let retry_after = retry_after.map(str::to_string);
    let ok = r#"{"choices":[{"message":{"role":"assistant","content":"recovered"},"finish_reason":"stop"}]}"#;
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buffer = [0u8; 8192];
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    let _ = String::from_utf8_lossy(&buffer[..read]);
                    let n = counter.fetch_add(1, Ordering::SeqCst);
                    let response = if n < fails {
                        let extra = retry_after
                            .as_deref()
                            .map(|v| format!("Retry-After: {v}\r\n"))
                            .unwrap_or_default();
                        let body = r#"{"status":429,"title":"Too Many Requests"}"#;
                        format!(
                            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    } else {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok}",
                            ok.len()
                        )
                    };
                    let _ = stream.write_all(response.as_bytes());
                    if n >= fails {
                        return;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return,
            }
        }
    });
    (format!("http://{address}"), hits)
}

/// A throttled request is retried, so one `429` no longer discards a whole run.
///
/// This is the companion to [`a_failed_request_is_an_ok_turn_that_says_why`]: the
/// failure field reports a *final* failure, and this pins that a transient one
/// never becomes final. Before the retry existed, a single `429` in the middle of
/// a 20-step delegation threw away every tool call the child had made, because
/// only its last message crosses back to the parent.
#[tokio::test]
async fn a_throttled_request_is_retried_and_the_turn_recovers() {
    use std::sync::atomic::Ordering;

    let (base_url, hits) = serve_then_succeed(1, Some("1"));

    let db = std::env::temp_dir().join(format!(
        "chat-retry-{}-{}.db",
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
    let mut observer = RecordingObserver::default();
    let mut approver = permissions::DenyApprover;
    let started = std::time::Instant::now();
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
    .expect("a retried turn is not an error");

    assert!(
        report.failure.is_none(),
        "the retry must leave no failure: {:?}",
        report.failure
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "the request must have been sent twice: once throttled, once retried"
    );
    // The provider asked for 1s; the retry must have honoured it rather than
    // falling back to the 250ms schedule, or a real rate limit would be ignored.
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(900),
        "Retry-After must be honoured, waited only {:?}",
        started.elapsed()
    );

    // The retried attempt's answer is the one in the transcript.
    let loaded = store.load_session(&session.id).unwrap();
    let assistant: Vec<&str> = loaded
        .messages
        .iter()
        .filter(|m| m.role == "assistant")
        .filter_map(|m| m.content.as_deref())
        .collect();
    assert_eq!(assistant, vec!["recovered"]);
}

/// A `Retry-After` longer than the session will honour stops the turn instead of
/// being clamped and hammered.
///
/// The clamp alone was a trap: a provider asking for two minutes got five
/// attempts spread over a window that was still shut, so the turn spent the whole
/// budget to arrive at the failure it could have reported at once — and the user
/// saw four "retrying in 15s" lines that could not have helped.
#[tokio::test]
async fn a_wait_longer_than_the_budget_stops_instead_of_hammering() {
    use std::sync::atomic::Ordering;

    let (base_url, hits) = serve_then_succeed(usize::MAX, Some("120"));

    let db = std::env::temp_dir().join(format!(
        "chat-retry-too-long-{}-{}.db",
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
    let mut observer = RecordingObserver::default();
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
    .expect("a failed request is not a turn-level error");

    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "a wait this session cannot honour must not be retried"
    );
    let failure = report.failure.as_deref().expect("the reason must survive");
    assert!(failure.contains("429"), "{failure:?}");

    // The user is told why waiting is what helps even though this turn stopped:
    // the failure is still a rate limit, and the sub-agent caveat says the same.
    assert!(
        observer.warnings.iter().any(|line| line.contains("120")),
        "the too-long wait must be explained: {:?}",
        observer.warnings
    );
    assert!(
        report.failure.is_some(),
        "the failure must be reported, not silently retried into the budget"
    );
}

/// A non-retryable status is reported at once instead of being retried.
///
/// Retrying a bad key or an unknown model would only delay the message the user
/// needs, so the status decides — not the attempt count.
#[tokio::test]
async fn a_client_error_is_not_retried() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buffer = [0u8; 8192];
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    let _ = String::from_utf8_lossy(&buffer[..read]);
                    counter.fetch_add(1, Ordering::SeqCst);
                    let body = r#"{"error":{"message":"invalid api key"}}"#;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return,
            }
        }
    });
    let base_url = format!("http://{address}");

    let db = std::env::temp_dir().join(format!(
        "chat-no-retry-{}-{}.db",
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
    let mut observer = RecordingObserver::default();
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
    .expect("a failed request is not a turn-level error");

    let failure = report.failure.as_deref().expect("the reason must survive");
    assert!(failure.contains("401"), "status must be reported: {failure:?}");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "a 401 must not be retried"
    );
}

/// Serves a denied tool call, then the same denied call again, then an answer.
///
/// Round 0 asks for `bash ls`; round 1 asks for `bash ls` again, which is what a
/// model does when a refusal reads like a transient error; round 2 answers. The
/// hit counter is what pins that the repeat did not cost a request beyond the
/// one the model itself spent.
fn serve_denied_then_denied_again() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    serve_denied_twice_then_ok("bash", r#"{"command":"ls"}"#)
}

fn serve_denied_twice_then_ok(
    tool: &str,
    arguments: &str,
) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    // Built with `serde_json` rather than a format string: the arguments are
    // themselves JSON, so interpolating them into a JSON string literal needs
    // escaping that is easy to get wrong (it was, and the turn failed to parse
    // its own stub).
    let tool = tool.to_string();
    let arguments = arguments.to_string();
    let denied = move |id: &str| {
        serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    // The same call id twice would make the provider's pairing
                    // ambiguous, so each round uses a fresh id, as a model would.
                    "tool_calls": [{
                        "id": id,
                        "type": "function",
                        "function": { "name": tool, "arguments": arguments }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        })
        .to_string()
    };
    let ok = r#"{"choices":[{"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}]}"#;
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buffer = [0u8; 8192];
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    let _ = String::from_utf8_lossy(&buffer[..read]);
                    let n = counter.fetch_add(1, Ordering::SeqCst);
                    let body = match n {
                        0 => denied("b1"),
                        1 => denied("b2"),
                        _ => ok.to_string(),
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    if n >= 2 {
                        return;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return,
            }
        }
    });
    (format!("http://{address}"), hits)
}

/// A scratch store plus a session with `rules`, for the denial tests.
fn denial_fixture(
    base_url: &str,
    rules: &[permissions::Rule],
    tag: &str,
) -> (store::Store, store::Session, ScratchDb) {
    let db = std::env::temp_dir().join(format!(
        "chat-{tag}-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let mut store = store::Store::open(&db).unwrap();
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url,
            model: "test-model",
            cwd: "/tmp",
            system_prompt: "sys",
            options_json: &options.to_json(),
            context_window: 0,
            permissions: rules,
            ..store::NewSession::default()
        })
        .unwrap();
    (store, session, ScratchDb(db))
}

/// A denied tool that the model asks for twice costs one refusal, not two.
#[tokio::test]
async fn a_denied_call_that_repeats_still_leaves_the_transcript_valid() {
    // The bug this pins: a refusal used to be worded like a transient error, so
    // the model re-asked. Each re-ask is a full request, and a real delegation
    // burned four in three seconds before the burst tripped the provider's rate
    // limit. The turn must still finish, and — the part that is easy to get
    // wrong — the second refusal must still be pushed to history, because the
    // assistant message carrying `b2` is already there and a provider rejects a
    // tool call with no matching result.
    let (base_url, hits) = serve_denied_then_denied_again();

    // A rule list that denies `bash` outright. Not an empty list: empty means
    // unrestricted, which is the opposite of what this test needs.
    let rules = permissions::Rule::deny_tool("bash");
    let (mut store, mut session, _cleanup) =
        denial_fixture(&base_url, std::slice::from_ref(&rules), "denied");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let mut history = vec![ChatMessage {
        role: "user".to_string(),
        content: Some("go".to_string()),
        tool_call_id: None,
        tool_calls: None,
    }];
    let mut next_seq = 1;
    let cancel = CancelToken::default();
    let mut observer = RecordingObserver::default();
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
    .expect("a denied tool is not a turn-level error");

    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "three rounds: two tool rounds and the answer"
    );

    // Both calls are answered in the store, and both refusals say the decision
    // is final. The second is worded as a repeat.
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
    assert_eq!(answered, vec!["b1", "b2"], "both calls need a result row");
    let first = tool_rows[0].content.as_deref().unwrap();
    let second = tool_rows[1].content.as_deref().unwrap();
    assert!(first.contains("not a transient failure"), "{first}");
    assert!(second.contains("already refused this turn"), "{second}");

    // History must be balanced: every assistant tool call has a tool reply.
    for (index, message) in history.iter().enumerate() {
        if let Some(calls) = &message.tool_calls {
            for call in calls {
                let answered = history
                    .iter()
                    .any(|reply| reply.tool_call_id.as_deref() == Some(call.id.as_str()));
                assert!(
                    answered,
                    "tool call {} at history[{index}] has no reply",
                    call.id
                );
            }
        }
    }
}

/// A denial the *user* made is not the same as one the policy made.
///
/// `Approval::Deny` answers this one prompt, and an approval timeout may just be
/// a UI that is slow or absent — neither proves that asking again would fail. So
/// they are deliberately not remembered: a repeat is explained again in full,
/// which is what keeps a timeout recoverable at all.
#[tokio::test]
async fn a_user_denial_is_not_remembered_as_a_policy_refusal() {
    let (base_url, hits) = serve_denied_twice_then_ok("bash", r#"{"command":"ls"}"#);
    // An `ask` rule pair: the policy refuses neither axis, so the approver is
    // asked. Both are needed — `bash` is gated by the tool axis *and* by
    // `allows_bash`, and a rule for only one leaves the other to the default
    // (which is to deny without ever prompting). The command string is matched
    // exactly, which is why `bash` is used here rather than a path tool whose
    // target defaults to the cwd.
    let rules = [
        permissions::Rule::ask_tool("bash"),
        permissions::Rule::ask_command("ls"),
    ];
    let (mut store, mut session, _cleanup) =
        denial_fixture(&base_url, &rules, "userdeny");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let mut history = vec![ChatMessage {
        role: "user".to_string(),
        content: Some("go".to_string()),
        tool_call_id: None,
        tool_calls: None,
    }];
    let mut next_seq = 1;
    let cancel = CancelToken::default();
    let mut observer = RecordingObserver::default();
    let mut approver = permissions::DenyApprover;
    run_turn(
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
    .expect("a user denial is not a turn-level error");

    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "the repeated call must still reach the approver"
    );
    let loaded = store.load_session(&session.id).unwrap();
    let tool_rows: Vec<_> = loaded
        .messages
        .iter()
        .filter(|message| message.role == "tool")
        .collect();
    // Both refusals are the *user* denial wording, not the "already refused"
    // shortcut, because remembered refusals belong to the policy alone.
    for row in &tool_rows {
        let text = row.content.as_deref().unwrap_or_default();
        assert!(
            text.contains("denied by the user"),
            "expected a user denial, got: {text}"
        );
        assert!(
            !text.contains("already refused this turn"),
            "a user denial must not be remembered: {text}"
        );
    }
}

/// Answers `Project` to every prompt, counting how many were asked.
struct ProjectApprover {
    asked: usize,
}

impl permissions::Approver for ProjectApprover {
    fn poll(&mut self, _request: &permissions::ApprovalRequest<'_>) -> Option<permissions::Approval> {
        self.asked += 1;
        Some(permissions::Approval::Project)
    }
}

#[tokio::test]
async fn answering_allow_for_this_project_writes_the_setting_and_stops_asking() {
    // The flow the feature exists for: a project needs a program the profile only
    // asks about, the user says "allow for this project", and the *next* session
    // in that directory starts already approved.
    let project = std::env::temp_dir().join(format!(
        "chat-project-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let _dir_cleanup = ScratchDir(project.clone());
    std::fs::create_dir_all(&project).unwrap();
    // The approvals file lives under `$HOME` by design, so point it inside this
    // test's scratch directory: writing to the real home is both a side effect
    // and, under the harness's own sandbox, read-only.
    let approvals = project.join("approvals");
    std::fs::create_dir_all(&approvals).unwrap();
    // SAFETY: `set_var` is unsafe only because it races with concurrent readers.
    // Nothing else in this process reads this variable, and the test owns it.
    unsafe { std::env::set_var("MY_RUST_HARNESS_APPROVALS", &approvals) };

    // A directory outside the launch directory, requested through the same
    // "allow for this project" answer. The grant has no `Rule` representation,
    // so it exercises the `access` half of the approvals file.
    let external = project.join("external");
    std::fs::create_dir_all(&external).unwrap();
    let external_text = external.to_string_lossy().to_string();
    tools::sandbox::set_access_grants(Vec::new());

    // `bun` is not in the default profile, so it only "asks"; so does a
    // `request_access` even though the tool axis allows it.
    let calls = serde_json::json!([
        {
            "id": "c1",
            "type": "function",
            "function": {
                "name": "bash",
                "arguments": serde_json::json!({"command": "bun --version"}).to_string()
            }
        },
        {
            "id": "c2",
            "type": "function",
            "function": {
                "name": "request_access",
                "arguments": serde_json::json!({
                    "path": external_text,
                    "access": "write"
                })
                .to_string()
            }
        }
    ])
    .to_string();
    let base_url = serve_one_tool_round(&calls);

    let db = std::env::temp_dir().join(format!(
        "chat-projectdb-{}.db",
        std::process::id()
    ));
    let _db_cleanup = ScratchDb(db.clone());
    let mut store = store::Store::open(&db).unwrap();

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    // Rules the user already has: a denial for `ls` proves the file did not
    // replace the profile, it was inserted before it.
    let profile = permissions::default_session_rules(project.to_str().unwrap());
    let mut session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: &base_url,
            model: "test-model",
            cwd: project.to_str().unwrap(),
            system_prompt: "sys",
            options_json: &options.to_json(),
            context_window: 0,
            permissions: &profile,
            ..store::NewSession::default()
        })
        .unwrap();

    let mut history = vec![ChatMessage {
        role: "user".to_string(),
        content: Some("check bun".to_string()),
        tool_call_id: None,
        tool_calls: None,
    }];
    let mut next_seq = 1;
    let cancel = CancelToken::default();
    let mut observer = RecordingObserver::default();
    let mut approver = ProjectApprover { asked: 0 };
    let _ = run_turn(
        &reqwest::Client::new(),
        &mut session,
        "key",
        &options,
        &mut history,
        &mut next_seq,
        &mut store,
        &mut observer,
        &mut approver,
        &Steering::default(),
        &cancel,
    )
    .await;
    assert_eq!(
        approver.asked, 2,
        "both the program and the directory should have asked"
    );

    // The approval was recorded in the *user's* file, not in the repository's:
    // `git checkout .` must not be able to revoke it, and a colleague must not
    // inherit it.
    let approval = permissions::user_approval_path(&project);
    let written = std::fs::read_to_string(&approval)
        .expect("answering `project` must record the approval");
    assert!(written.contains("bun"), "the approval names the program: {written}");
    assert!(
        written.contains("\"access\"") && written.contains(&external_text),
        "the directory grant must be in the same user file: {written}"
    );
    // A project directory grant is file-backed, not a session row entry.
    assert!(
        session.sandbox_grants.is_empty(),
        "a project grant must not be written to the session row: {:?}",
        session.sandbox_grants
    );
    assert!(
        !project.join(".agents/settings.json").exists(),
        "nothing may be written into the repository on the user's behalf"
    );

    // Next session: no prompt for `bun` any more.
    crate::turn::forget_project_settings(project.to_str().unwrap());
    let next = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: &base_url,
            model: "test-model",
            cwd: project.to_str().unwrap(),
            system_prompt: "sys",
            options_json: &options.to_json(),
            context_window: 0,
            permissions: &profile,
            ..store::NewSession::default()
        })
        .unwrap();
    let grants = crate::turn::turn_grants(&next);
    assert!(
        grants
            .iter()
            .any(|grant| grant.path == external_text && grant.write),
        "the project directory grant must survive a restart: {grants:?}"
    );
    // A production turn installs this set before building the policy.
    tools::sandbox::set_access_grants(grants);
    let policy = crate::turn::policy_for_session(&next);
    assert_eq!(
        policy
            .allows(&permissions::Action::run_command("bun"))
            .unwrap(),
        permissions::Verdict::Allowed,
        "a recorded project approval must survive a restart"
    );
    assert_eq!(
        policy
            .allows(&permissions::Action::write_file(external.join("note.txt").to_string_lossy()))
            .unwrap(),
        permissions::Verdict::Allowed,
        "the recorded directory grant must apply to the file tools too"
    );
    // The profile is still in force behind the project block.
    assert_eq!(
        policy
            .allows(&permissions::Action::run_command("ls"))
            .unwrap(),
        permissions::Verdict::Denied
    );
    tools::sandbox::set_access_grants(Vec::new());
    crate::turn::forget_project_settings(project.to_str().unwrap());
}
