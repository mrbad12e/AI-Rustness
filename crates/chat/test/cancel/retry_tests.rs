use super::*;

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

    let mut history = vec![ChatMessage::new(Role::USER, "go")];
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

    let mut history = vec![ChatMessage::new(Role::USER, "go")];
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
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

    let mut history = vec![ChatMessage::new(Role::USER, "go")];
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
    assert!(
        failure.contains("401"),
        "status must be reported: {failure:?}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1, "a 401 must not be retried");
}

/// Serves a `200` whose body is reset before a single delta is written to the
/// first `fails` connections, then one good reply.
///
/// The measured failure this pins: an upstream proxy answered `200`, forwarded
/// nothing, and the socket died with `Connection reset by peer` while reqwest was
/// reading the body. That is a `Failure::StreamInterrupted` with
/// `received_output: false`, and it used to be reported at once — while the very
/// same reset one moment earlier, during `send()`, was a `Failure::Connection` and
/// was retried. Which side of the response headers the reset fell on decided
/// whether the turn recovered, which is a timing accident, not a policy.
///
/// The first reply is `200` with a `Content-Length` it never fulfils: the
/// connection is dropped mid-body, so reqwest fails while reading the body exactly
/// as it does in the field.
fn serve_reset_before_any_delta(
    fails: usize,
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
                    if n < fails {
                        // Headers that promise a body, then a dropped connection
                        // instead of it: the failure lands in the body read, exactly
                        // as in the field. Nothing was ever sent to the observer, so
                        // the retry cannot duplicate output.
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                              Content-Length: 4096\r\nConnection: close\r\n\r\n",
                        );
                        let _ = stream.flush();
                    } else {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok}",
                            ok.len()
                        );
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


/// Serves an OpenAI SSE stream whose first `fails` replies are a status-less
/// provider error event, then one good streamed reply.
///
/// This is the shape xingchi and similar relays send: HTTP `200`,
/// `text/event-stream`, no deltas, then
/// `data: {"error":{"message":"Upstream request failed","type":"upstream_error"}}`.
/// The gateway supplies no numeric status, so the failure used to land in
/// `Failure::Malformed` and the turn stopped immediately with "Unreadable chat
/// request". Before any delta nothing was shown, so the retry policy must treat it
/// like any other transient pre-output stream failure.
fn serve_stream_error_then_succeed(
    fails: usize,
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
    let upstream_error =
        "data: {\"error\":{\"message\":\"Upstream request failed\",\"type\":\"upstream_error\"}}\n\n";
    let recovered = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"recovered\"}}]}\n\n",
        "data: [DONE]\n\n"
    );
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buffer = [0u8; 8192];
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    let _ = String::from_utf8_lossy(&buffer[..read]);
                    let n = counter.fetch_add(1, Ordering::SeqCst);
                    let body = if n < fails { upstream_error } else { recovered };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
    (format!("http://{address}"), hits)
}

/// A status-less provider error frame before any delta is retried and recovered.
#[tokio::test]
async fn a_stream_error_before_any_output_is_retried_and_the_turn_recovers() {
    use std::sync::atomic::Ordering;

    let (base_url, hits) = serve_stream_error_then_succeed(1);

    let db = std::env::temp_dir().join(format!(
        "chat-retry-stream-error-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let mut store = store::Store::open(&db).unwrap();
    let _cleanup = ScratchDb(db);

    let options = SessionOptions::from_json(r#"{"stream":true}"#);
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

    let mut history = vec![ChatMessage::new(Role::USER, "go")];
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
    .expect("a retried turn is not an error");

    assert!(
        report.failure.is_none(),
        "the upstream error before output must be retried: {:?}",
        report.failure
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "the request must have been sent twice: once errored, once recovered"
    );

    let loaded = store.load_session(&session.id).unwrap();
    let assistant: Vec<&str> = loaded
        .messages
        .iter()
        .filter(|message| message.role == "assistant")
        .filter_map(|message| message.content.as_deref())
        .collect();
    assert_eq!(assistant, vec!["recovered"]);
}

/// Every throttled attempt announces itself in the one shape the user reads, and
/// the budget outlasts a provider's minute.
///
/// The measured annoyance: at a per-minute request limit the harness spent its
/// five attempts inside the same closed window and stopped, so the conversation
/// only moved again once the user typed "continue". Twelve attempts over the 1s,
/// 2s, 4s, 8s schedule is 71s of patience, which crosses the window; and the line
/// the user sees is now "Retry after <s> seconds - Attempt <i> - Code <n>" rather
/// than a wrapped failure message with an attempt fraction.
#[tokio::test]
async fn a_spent_rate_limit_budget_announces_every_attempt() {
    use std::sync::atomic::Ordering;

    // Forever, so the budget is what ends the turn rather than a late recovery.
    let (base_url, hits) = serve_then_succeed(usize::MAX, Some("3"));

    let db = std::env::temp_dir().join(format!(
        "chat-retry-line-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let mut store = store::Store::open(&db).unwrap();
    let _cleanup = ScratchDb(db);

    // One session, and a budget small enough that the test ends within a minute;
    // the shape of the line is what is pinned, not the size of the default budget.
    let mut options = SessionOptions::from_json(r#"{"stream":false}"#);
    options.retry_attempts = 3;
    options.retry_max_wait_secs = 15;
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

    let mut history = vec![ChatMessage::new(Role::USER, "go")];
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

    // Three attempts, so two waits are announced and the third failure is final.
    assert_eq!(
        hits.load(Ordering::SeqCst),
        3,
        "the budget must be spent before the turn stops"
    );
    let retries: Vec<&String> = observer
        .infos
        .iter()
        .filter(|line| line.starts_with("Retry after "))
        .collect();
    assert_eq!(retries.len(), 2, "{:?}", observer.infos);
    // The provider's `Retry-After: 3` is honoured over the backoff schedule, so
    // both lines say 3 rather than the 1s then 2s the schedule would have chosen.
    assert_eq!(
        *retries[0], "Retry after 3 seconds - Attempt 1 - Code 429",
        "{:?}",
        observer.infos
    );
    assert_eq!(
        *retries[1], "Retry after 3 seconds - Attempt 2 - Code 429",
        "{:?}",
        observer.infos
    );
    assert!(report.failure.as_deref().is_some_and(|f| f.contains("429")));
}

/// The default budget has to outlast a provider's minute, or a per-minute limit
/// still needs the user to type "continue".
#[test]
fn the_default_budget_outlasts_a_per_minute_limit() {
    use chat_protocol::DEFAULT_RETRY_ATTEMPTS;

    // The schedule the loop follows: base 1s, doubling to an 8s cap.
    let total: u64 = (0..DEFAULT_RETRY_ATTEMPTS - 1)
        .map(|attempt| crate::retry::retry_delay(attempt).as_secs())
        .sum();
    assert!(
        total >= 60,
        "the default budget waits only {total}s over {} attempts, less than the \
         window a per-minute limit reopens on",
        DEFAULT_RETRY_ATTEMPTS - 1
    );
}

/// A connection reset while reading the body — before any delta — is retried.
///
/// This is the other half of [`a_throttled_request_is_retried_and_the_turn_recovers`]:
/// the failure is a transport error rather than a status, so nothing about the
/// retry policy's status rules applies to it, and the `started()` flag is the only
/// thing that decides whether re-issuing is safe.
#[tokio::test]
async fn a_reset_before_any_output_is_retried_and_the_turn_recovers() {
    use std::sync::atomic::Ordering;

    let (base_url, hits) = serve_reset_before_any_delta(1);

    let db = std::env::temp_dir().join(format!(
        "chat-retry-reset-{}-{}.db",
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

    let mut history = vec![ChatMessage::new(Role::USER, "go")];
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
    .expect("a retried turn is not an error");

    assert!(
        report.failure.is_none(),
        "an empty stream lost nothing and must be re-issued: {:?}",
        report.failure
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "the request must have been sent twice: once reset, once recovered"
    );

    let loaded = store.load_session(&session.id).unwrap();
    let assistant: Vec<&str> = loaded
        .messages
        .iter()
        .filter(|message| message.role == "assistant")
        .filter_map(|message| message.content.as_deref())
        .collect();
    assert_eq!(assistant, vec!["recovered"]);
}
