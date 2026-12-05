//! The one retry policy for model requests.
//!
//! Every path that talks to a provider shares these rules, because they were
//! learned the hard way and re-deriving them per call site produced two copies
//! that disagreed: the chat turn backed off 1s/2s/4s/8s and honoured a
//! `Retry-After`, while the `/models` fetch used 250/500/1000ms and ignored the
//! header, so a throttled provider that *said* how long to wait was still
//! hammered by one of them.
//!
//! What is retried is deliberately narrow: a `429`, a server error, a connection
//! failure, and a timeout are all safe to re-issue. A `401`/`404`/`400` is not —
//! retrying a bad key only delays the message the user needs — and neither is a
//! failure after a response body has started streaming, because those deltas were
//! already shown and a second attempt would duplicate them.

use std::time::Duration;

/// Exponential backoff base: 1s, 2s, 4s, 8s, then capped.
pub const RETRY_BASE_DELAY_MS: u64 = 1_000;
/// Cap on one backoff step, so a widened attempt budget never waits unboundedly.
pub const RETRY_MAX_DELAY_MS: u64 = 8_000;

/// `429 Too Many Requests` and server errors are worth retrying; other client
/// errors (bad key, wrong URL, no such model) are not — retrying those only
/// delays the message the user needs.
pub fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

/// Exponential backoff for the given zero-based attempt.
pub fn retry_delay(attempt: usize) -> Duration {
    let factor = 1u64 << attempt.min(4);
    Duration::from_millis((RETRY_BASE_DELAY_MS * factor).min(RETRY_MAX_DELAY_MS))
}

/// The provider's `Retry-After`, when it sent one this can act on.
///
/// The spec allows either a delay in seconds or an HTTP date; only the numeric
/// form is honoured, because a date would need the wall clock and a skewed one is
/// worse than plain backoff. `Retry-After: 0` is deliberately ignored so a
/// provider that answers instantly is not hammered in a tight loop.
pub fn retry_after(headers: &reqwest::header::HeaderMap, max_wait: Duration) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let seconds: u64 = value.trim().parse().ok()?;
    if seconds == 0 {
        return None;
    }
    Some(Duration::from_secs(seconds).min(max_wait))
}

/// How long to wait before the next attempt: the provider's own instruction when
/// it gave one this can act on, the backoff schedule otherwise.
///
/// A provider that says how long to wait knows better than the schedule; that is
/// the whole point of the header.
pub fn wait_before_retry(
    headers: Option<&reqwest::header::HeaderMap>,
    attempt: usize,
    max_wait: Duration,
) -> Duration {
    headers
        .and_then(|headers| retry_after(headers, max_wait))
        .unwrap_or_else(|| retry_delay(attempt))
}

/// Whether a failure string describes something that may succeed on a new
/// attempt: a rate limit, a server error, or a connection failure.
///
/// The turn reports a provider failure as text, so this reads the same
/// `HTTP error {status}: …` / `Failed to send chat request: …` shapes those call
/// sites build. It exists so a *delegation* can tell the parent model whether
/// re-issuing the same call is worth trying, instead of leaving a `429` looking
/// like a permanent dead end.
pub fn is_retryable_failure(message: &str) -> bool {
    if message.starts_with("Failed to send chat request")
        || message.starts_with("Failed to send responses request")
    {
        return true;
    }
    let Some(rest) = message.strip_prefix("HTTP error ") else {
        return false;
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let Ok(code) = digits.parse::<u16>() else {
        return false;
    };
    reqwest::StatusCode::from_u16(code).is_ok_and(is_retryable_status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_only_transient_or_rate_limited_statuses() {
        for status in [
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            reqwest::StatusCode::BAD_GATEWAY,
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            reqwest::StatusCode::GATEWAY_TIMEOUT,
        ] {
            assert!(is_retryable_status(status), "{status} should be retried");
        }
        for status in [
            reqwest::StatusCode::BAD_REQUEST,
            reqwest::StatusCode::UNAUTHORIZED,
            reqwest::StatusCode::FORBIDDEN,
            reqwest::StatusCode::NOT_FOUND,
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
        ] {
            assert!(
                !is_retryable_status(status),
                "{status} must fail at once, not be retried"
            );
        }
    }

    #[test]
    fn retry_delay_backs_off_with_a_cap() {
        assert_eq!(retry_delay(0), Duration::from_millis(1_000));
        assert_eq!(retry_delay(1), Duration::from_millis(2_000));
        assert_eq!(retry_delay(2), Duration::from_millis(4_000));
        assert_eq!(retry_delay(3), Duration::from_millis(8_000));
        assert_eq!(retry_delay(99), Duration::from_millis(8_000));
    }

    /// A provider's own instruction replaces the schedule, up to the clamp.
    fn headers(retry_after: &str) -> reqwest::header::HeaderMap {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::RETRY_AFTER,
            retry_after.parse().unwrap(),
        );
        headers
    }

    #[test]
    fn retry_after_is_honoured_and_clamped() {
        let max_wait = Duration::from_secs(15);
        assert_eq!(
            retry_after(&headers("2"), max_wait),
            Some(Duration::from_secs(2))
        );
        // Clamped, so an hour-long demand cannot hang an interactive turn.
        assert_eq!(
            retry_after(&headers("3600"), max_wait),
            Some(Duration::from_secs(15))
        );
    }

    #[test]
    fn zero_and_non_numeric_retry_after_fall_back_to_the_schedule() {
        let max_wait = Duration::from_secs(15);
        // `0` is ignored so an instant provider is not hammered in a tight loop.
        assert_eq!(retry_after(&headers("0"), max_wait), None);
        // The HTTP-date form is not honoured: a skewed clock is worse than backoff.
        assert_eq!(retry_after(&headers("Wed, 21 Oct 2015 07:28:00 GMT"), max_wait), None);
        assert_eq!(retry_after(&reqwest::header::HeaderMap::new(), max_wait), None);
    }

    #[test]
    fn a_header_beats_the_schedule_and_absence_falls_back() {
        let max_wait = Duration::from_secs(15);
        // The schedule would say 4s for attempt 2; the header wins.
        assert_eq!(
            wait_before_retry(Some(&headers("1")), 2, max_wait),
            Duration::from_secs(1)
        );
        assert_eq!(
            wait_before_retry(None, 2, max_wait),
            Duration::from_millis(4_000)
        );
    }

    /// The string forms the turn actually produces, so the parent model can be
    /// told whether re-issuing a delegation is worth it.
    #[test]
    fn only_transient_failures_are_worth_another_attempt() {
        assert!(is_retryable_failure(
            "HTTP error 429 Too Many Requests: {\"status\":429}"
        ));
        assert!(is_retryable_failure("HTTP error 503 Service Unavailable: busy"));
        assert!(is_retryable_failure(
            "Failed to send chat request: error sending request for url"
        ));
        // A bad key or a wrong model is permanent: retrying it wastes a turn.
        assert!(!is_retryable_failure("HTTP error 401 Unauthorized: no key"));
        assert!(!is_retryable_failure("HTTP error 404 Not Found: no such model"));
        assert!(!is_retryable_failure("response has no choice"));
        assert!(!is_retryable_failure("HTTP error 4290 nonsense"));
    }
}