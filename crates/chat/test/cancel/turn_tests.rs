use super::*;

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

    let mut history = vec![ChatMessage::new(Role::USER, "go")];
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

    assert!(
        report.cancelled,
        "the report must say the turn was cancelled"
    );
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

/// A provider cannot execute a tool that was not offered to this turn.
/// Even if the provider returns an invented name, the call is answered and
/// persisted as an error instead of falling through to tool dispatch.
#[tokio::test]
async fn an_unoffered_tool_call_is_rejected_and_persisted() {
    let calls = r#"[
        {"id":"unknown-1","type":"function","function":{"name":"not_a_tool","arguments":"{}"}}
    ]"#;
    let base_url = serve_one_tool_round(calls);
    let db = std::env::temp_dir().join(format!(
        "chat-unoffered-{}-{}.db",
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
    let mut observer = CancelOnFirstTool {
        token: cancel.clone(),
        seen: 0,
    };
    let mut approver = permissions::DenyApprover;
    run_turn_with(
        &reqwest::Client::new(),
        &mut session,
        "",
        &options,
        &mut history,
        &mut next_seq,
        &mut store,
        &mut observer,
        &mut approver,
        &["list_dir".to_string()],
        &cancel,
        None,
        None,
    )
    .await
    .expect("an unoffered tool is a tool error, not a turn error");
    assert_eq!(
        observer.seen, 1,
        "the attempted call is reported to observers"
    );

    let loaded = store.load_session(&session.id).unwrap();
    let results: Vec<_> = loaded
        .messages
        .iter()
        .filter(|message| message.role == "tool")
        .collect();
    assert_eq!(results.len(), 1, "one call needs one persisted result");
    assert_eq!(results[0].tool_call_id.as_deref(), Some("unknown-1"));
    let content = results[0].content.as_deref().unwrap_or_default();
    assert!(content.contains("not_a_tool"), "{content}");
    assert!(content.contains("not offered for this turn"), "{content}");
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

    // Three attempts keep this failure-reporting regression fast; the retry policy
    // itself owns the production default budget.
    let mut options = SessionOptions::from_json(r#"{"stream":false}"#);
    options.retry_attempts = 3;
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

    let mut history = vec![ChatMessage::new(Role::USER, "go")];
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
