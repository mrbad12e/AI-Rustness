use super::*;

#[test]
fn options_default_and_round_trip() {
    // Thinking is the default mode; only an explicit `false` turns it off.
    assert!(SessionOptions::from_json("{}").thinking);
    assert!(SessionOptions::from_json("not json").thinking);
    assert!(SessionOptions::default().thinking);
    assert!(!SessionOptions::from_json(r#"{"thinking":false}"#).thinking);
    // New sessions stream by default; explicit stored options still win.
    assert!(SessionOptions::default().stream);

    let enabled = SessionOptions::from_json(r#"{"thinking":true}"#);
    assert!(enabled.thinking);
    assert_eq!(enabled.tool_choice, "auto");
    assert!(!enabled.stream);

    let reparsed = SessionOptions::from_json(&enabled.to_json());
    assert!(reparsed.thinking);
    assert_eq!(reparsed.tool_choice, "auto");
}

/// The retry budget is a property of the running binary, not of the session, so
/// it must not survive a round trip — and a skipped field must still arrive with
/// its default rather than `0`.
///
/// This is a regression test: `#[serde(skip)]` alone deserializes to
/// `usize::default()`, which is 0 attempts, so every stored session would have
/// retried nothing at all while the default-built ones retried five times.
#[test]
fn retry_budget_defaults_on_parse_but_is_not_persisted() {
    use chat_protocol::{
        DEFAULT_REQUEST_TIMEOUT_SECS, DEFAULT_RETRY_ATTEMPTS, DEFAULT_RETRY_MAX_WAIT_SECS,
    };

    // A stored row from before this existed, and any stored row at all, gets the
    // current default — never 0, which would mean "never send the request".
    let stored =
        SessionOptions::from_json(r#"{"thinking":true,"stream":false,"tool_choice":"auto"}"#);
    assert_eq!(stored.retry_attempts, DEFAULT_RETRY_ATTEMPTS);
    assert_eq!(stored.retry_max_wait_secs, DEFAULT_RETRY_MAX_WAIT_SECS);
    assert_eq!(stored.request_timeout_secs, DEFAULT_REQUEST_TIMEOUT_SECS);
    assert_eq!(
        SessionOptions::from_json("{}").retry_attempts,
        DEFAULT_RETRY_ATTEMPTS
    );
    assert_eq!(
        SessionOptions::from_json("not json").retry_attempts,
        DEFAULT_RETRY_ATTEMPTS
    );

    // A widened budget is a runtime override, so it is not written to disk: a
    // resumed session must not be frozen on whichever build last saved the row.
    let mut widened = SessionOptions::default();
    widened.retry_attempts = 9;
    widened.retry_max_wait_secs = 40;
    widened.request_timeout_secs = 30;
    let json = widened.to_json();
    assert!(
        !json.contains("retry"),
        "the budget must not be persisted: {json}"
    );
    assert!(
        !json.contains("timeout"),
        "the timeout must not be persisted: {json}"
    );
    let reparsed = SessionOptions::from_json(&json);
    assert_eq!(reparsed.retry_attempts, DEFAULT_RETRY_ATTEMPTS);
    assert_eq!(reparsed.retry_max_wait_secs, DEFAULT_RETRY_MAX_WAIT_SECS);
    assert_eq!(reparsed.request_timeout_secs, DEFAULT_REQUEST_TIMEOUT_SECS);
}

/// Out-of-range budgets are pulled back, so the retry loop can trust the number:
/// 0 attempts would mean "never send", and an unbounded value is a hung turn.
///
/// The two seconds fields differ on purpose: for them `0` is a *documented*
/// opt-in ("no clamp", "no silence bound"), so it maps to `None` rather than to a
/// clamped 1, and only absurdly large values are pulled back.
#[test]
fn retry_budget_is_clamped_to_something_usable() {
    use chat_protocol::{MAX_REQUEST_TIMEOUT_SECS, MAX_RETRY_ATTEMPTS, MAX_RETRY_MAX_WAIT_SECS};

    let mut options = SessionOptions::default();
    options.retry_attempts = 0;
    assert_eq!(options.effective_retry_attempts(), 1);

    // Zero seconds means "no limit" for both, which is the only way to ask for it.
    options.retry_max_wait_secs = 0;
    options.request_timeout_secs = 0;
    assert_eq!(options.effective_retry_max_wait_secs(), None);
    assert_eq!(options.effective_request_timeout_secs(), None);

    options.retry_attempts = usize::MAX;
    options.retry_max_wait_secs = u64::MAX;
    options.request_timeout_secs = u64::MAX;
    assert_eq!(options.effective_retry_attempts(), MAX_RETRY_ATTEMPTS);
    assert_eq!(
        options.effective_retry_max_wait_secs(),
        Some(MAX_RETRY_MAX_WAIT_SECS)
    );
    assert_eq!(
        options.effective_request_timeout_secs(),
        Some(MAX_REQUEST_TIMEOUT_SECS)
    );
}
