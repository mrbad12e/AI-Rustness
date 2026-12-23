//! How an SSE `error` payload is classified, and why `started` decides it.
//!
//! The measured failure this pins: a gateway answered `200`, streamed no deltas, and
//! sent an error event carrying `504`. That was reported as an unreadable stream, so
//! the retry policy saw a permanent failure and the turn stopped at once — even though
//! the identical code on the status line would have been retried.

use serde_json::json;

use crate::retry::Failure;
use crate::stream::{PayloadError, payload_failure, provider_status};

#[test]
fn a_streamed_5xx_before_any_delta_is_a_retryable_server_error() {
    let failure = payload_failure(
        PayloadError::Provider {
            status: Some(504),
            body: "upstream timed out".to_string(),
        },
        false,
    );
    assert!(
        matches!(failure, Failure::ServerError { status: 504, .. }),
        "{failure:?}"
    );
    assert!(
        failure.is_retryable(),
        "a 504 before its first token must be retried, not reported as permanent"
    );
}

#[test]
fn a_streamed_429_before_any_delta_is_a_rate_limit() {
    let failure = payload_failure(
        PayloadError::Provider {
            status: Some(429),
            body: "slow down".to_string(),
        },
        false,
    );
    assert!(
        matches!(failure, Failure::RateLimited { .. }),
        "{failure:?}"
    );
    assert!(failure.is_retryable());
}

#[test]
fn the_same_error_after_output_is_never_retried() {
    // Once a delta was forwarded, a second attempt would duplicate it in the
    // transcript, so the identical event is a malformed stream — not retryable.
    let failure = payload_failure(
        PayloadError::Provider {
            status: Some(503),
            body: "busy".to_string(),
        },
        true,
    );
    assert!(!failure.is_retryable());
    assert!(matches!(failure, Failure::Malformed { .. }), "{failure:?}");
}

#[test]
fn a_client_error_event_is_permanent() {
    let failure = payload_failure(
        PayloadError::Provider {
            status: Some(400),
            body: "bad request".to_string(),
        },
        false,
    );
    assert!(!failure.is_retryable());
}


#[test]
fn a_status_less_streamed_error_before_any_delta_is_retryable() {
    let failure = payload_failure(
        PayloadError::Provider {
            status: None,
            body: "Upstream request failed".to_string(),
        },
        false,
    );
    assert!(
        matches!(
            failure,
            Failure::StreamInterrupted {
                received_output: false,
                ..
            }
        ),
        "{failure:?}"
    );
    assert!(
        failure.is_retryable(),
        "an upstream stream error before its first token must be retried"
    );
    let message = failure.message("chat request");
    assert!(message.contains("Upstream request failed"), "{message}");
    assert!(
        crate::retry::is_retryable_failure(&message),
        "a delegation must also see the flattened message as retryable: {message}"
    );
}

#[test]
fn a_status_less_streamed_error_after_output_is_never_retried() {
    let failure = payload_failure(
        PayloadError::Provider {
            status: None,
            body: "Upstream request failed".to_string(),
        },
        true,
    );
    assert!(!failure.is_retryable());
    assert!(matches!(failure, Failure::Malformed { .. }), "{failure:?}");
}

#[test]
fn a_status_is_read_from_where_the_providers_actually_put_it() {
    // Gemini / proxies: a numeric `code` inside the error object.
    assert_eq!(
        provider_status(&json!({"error": {"code": 503, "message": "unavailable"}})),
        Some(503)
    );
    // Gateways: `error.status`.
    assert_eq!(
        provider_status(&json!({"error": {"status": 504, "message": "timeout"}})),
        Some(504)
    );
    // No status at all: a symbolic type is not one, and inventing a number would
    // classify the failure on a guess.
    assert_eq!(
        provider_status(&json!({"error": {"type": "overloaded_error"}})),
        None
    );
    assert_eq!(provider_status(&json!({"type": "error"})), None);
}
