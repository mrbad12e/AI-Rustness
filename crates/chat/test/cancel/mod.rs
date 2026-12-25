//! Unit tests for cancellation at tool boundaries.
//!
//! The behavioural test drives a real `run_turn` against a loopback HTTP server
//! that replays one assistant message asking for several tool calls. That is the
//! only way to pin the property this step exists for: after a cancellation, no
//! tool call in the batch is left unanswered in the store.

use super::*;

use chat_protocol::Role;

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

/// Serves one `429 Too Many Requests` reply to every request, forever.
///
/// The body is deliberately the provider's own wording so the test can assert
/// that the *provider's* message survives the trip into the report, not just a
/// generic "request failed". The accept loop's deadline comfortably outlasts
/// the retry budget, while tests that only need one response use a three-attempt
/// option override to avoid waiting through the production default.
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

/// Collects the error strings the turn reports, so the test can also pin that
/// the user still sees the failure on screen.
#[derive(Default)]
struct RecordingObserver {
    errors: Vec<String>,
    /// The advice lines. A failure the user can act on is worth more than the
    /// status code alone, so the test asserts the turn actually emitted them.
    warnings: Vec<String>,
    /// The progress lines, where the per-attempt "Retry after …" notice lands.
    infos: Vec<String>,
}

impl chat_protocol::ChatObserver for RecordingObserver {
    fn error(&mut self, text: &str) {
        self.errors.push(text.to_string());
    }

    fn warning(&mut self, text: &str) {
        self.warnings.push(text.to_string());
    }

    fn info(&mut self, text: &str) {
        self.infos.push(text.to_string());
    }
}

/// Serves `429` for the first `fails` requests, then one good response.
///
/// Returns the base URL and a counter of requests actually received, so a test
/// can assert the retry happened rather than inferring it from the timing.
fn serve_then_succeed(
    fails: usize,
    retry_after: Option<&str>,
) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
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
    let ok =
        r#"{"choices":[{"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}]}"#;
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

/// Answers `Project` to every prompt, counting how many were asked.
struct ProjectApprover {
    asked: usize,
}

impl permissions::Approver for ProjectApprover {
    fn poll(
        &mut self,
        _request: &permissions::ApprovalRequest<'_>,
    ) -> Option<permissions::Approval> {
        self.asked += 1;
        Some(permissions::Approval::Project)
    }
}

mod background;
mod denial;
mod dialects;
mod init;
mod project_allow;
mod repeat_denial;
mod retry_tests;
mod token;
mod turn_tests;
