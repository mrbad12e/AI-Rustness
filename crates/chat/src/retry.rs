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
//! failure, a timeout, and a stream that died **before any delta** are all safe to
//! re-issue. A `401`/`404`/`400` is not — retrying a bad key only delays the
//! message the user needs — and neither is a failure after a response body has
//! started streaming, because those deltas were already shown and a second attempt
//! would duplicate them.
//!
//! [`Failure`] is the classification those rules produce: the status (or the
//! transport error) is matched **once**, here, and the rest of the crate carries
//! the reason instead of re-reading a status code or sniffing a message string.
//! The failure is still *reported* as the `HTTP error {status}: …` text the rest
//! of the harness already reads, so classifying it did not change what a user or
//! a log sees — it added the two things that string could not carry: whether
//! another attempt is worth it, and what the reader should do instead.

use std::time::Duration;

/// Exponential backoff base: 1s, 2s, 4s, 8s, then capped.
pub const RETRY_BASE_DELAY_MS: u64 = 1_000;
/// Cap on one backoff step, so a widened attempt budget never waits unboundedly.
pub const RETRY_MAX_DELAY_MS: u64 = 8_000;

/// The longest error body quoted in a failure message.
///
/// A provider's error page is not worth a transcript row, and the models list is
/// the one place that used to clip it while every other path dumped the body
/// verbatim. One cap, applied where the `Failure` is built, so no call site has
/// to remember.
pub const ERROR_BODY_LIMIT: usize = 500;

/// Reported to the user *and* carried in `TurnReport::failure`, so a delegation
/// that stopped this way can distinguish an interruption from a provider error.
pub const CANCELLED_WHILE_RETRYING: &str =
    "cancelled by the user while waiting to retry the model request";

/// Appended to a [`Failure::StreamInterrupted`] message when the stream died
/// **before** any delta reached the user, so [`is_retryable_failure`] can still
/// see the distinction after the failure has been flattened to a string for a
/// `SubagentReport`.
///
/// A marker inside the message rather than a prefix, because the reported text
/// keeps the historical `Failed while reading {request}: …` shape for both
/// branches — only one of the two is worth another attempt. Deliberately short:
/// it lands in `TurnReport::failure` and in a sub-agent's `[stopped: …]` caveat,
/// while the sentence a *user* reads is [`Failure::advice`]'s.
pub const STREAM_DIED_BEFORE_OUTPUT: &str = "(no output received)";

/// How a model request failed, as far as the retry policy is concerned.
///
/// The variants exist because the status code alone is not enough to act on: a
/// `429` that asked for a two-minute wait, and a `429` from a key with no quota
/// left, are the same status and want opposite decisions, and a `400` whose body
/// says `context length` needs different advice from a `400` the provider returns
/// for a malformed field. Both of those are matched here, once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// `429`: the account is sending faster than the provider allows.
    RateLimited {
        body: String,
        wait: Option<Duration>,
    },
    /// `5xx`: the provider broke, not the request.
    ServerError {
        status: u16,
        body: String,
        wait: Option<Duration>,
    },
    /// No response at all: DNS, TLS, refused connection, reset mid-headers.
    Connection { detail: String },
    /// No response within the attempt budget. Retryable, because a provider that
    /// is slow for one attempt is often fast for the next.
    Timeout { detail: String },
    /// A `400`/`422` whose body blames the context window. Retrying is pointless,
    /// so the advice is to shrink the conversation rather than to try again.
    ContextTooLong { status: u16, body: String },
    /// `401`/`403`: the key, or what it is allowed to reach.
    Auth { status: u16, body: String },
    /// `404`: usually a wrong `base_url` or a model the account cannot see.
    NotFound { status: u16, body: String },
    /// A `2xx` whose body or stream could not be decoded: bad JSON, a chunk that
    /// is not a delta, a reply with no choice. The provider answered, so there is
    /// no status to report and nothing to retry — re-reading the same bytes fails
    /// the same way. Transport-level detail only.
    Malformed { detail: String },
    /// The body stopped mid-reply: a dropped connection, a chunk with no terminator
    /// or a failure while reading one.
    ///
    /// Distinguishable from [`Failure::Malformed`] because retrying it is *safe in
    /// principle* — the bytes were fine, the connection was not. `received_output`
    /// records whether any delta reached the user, and that is the whole rule: with
    /// nothing shown the reply can be re-issued (so `is_retryable` is true), and
    /// once something is shown a second attempt would duplicate it in the
    /// transcript. The same error before the response headers is a
    /// [`Failure::Connection`]; this variant is the one that arrived after them.
    StreamInterrupted {
        detail: String,
        received_output: bool,
    },
    /// The user stopped the turn while it waited to retry. Not a provider failure
    /// at all, which is why it is not retryable *and* not reported as an error.
    Cancelled,
    /// Any other status. No advice, because nothing about it is predictable.
    Other { status: u16, body: String },
}

impl Failure {
    /// Classifies a non-success response from what could be read of it.
    ///
    /// `wait` is the provider's own `Retry-After`, **unclamped**: the classifier
    /// does not decide how long the harness is willing to wait, it only records
    /// what was asked. Keeping the raw value is what lets a caller tell "no header"
    /// from "longer than I will wait" and stop instead of clamping and retrying —
    /// a clamp alone would spend the whole budget inside a window that is shut.
    pub fn from_status(status: reqwest::StatusCode, body: String, wait: Option<Duration>) -> Self {
        let code = status.as_u16();
        let body = clip_body(&body);
        match code {
            429 => Failure::RateLimited { body, wait },
            401 | 403 => Failure::Auth { status: code, body },
            404 => Failure::NotFound { status: code, body },
            _ if status.is_server_error() => Failure::ServerError {
                status: code,
                body,
                wait,
            },
            _ if is_context_length_failure(&body) => Failure::ContextTooLong { status: code, body },
            _ => Failure::Other { status: code, body },
        }
    }

    /// Classifies a transport error (`reqwest::Error` before any response).
    ///
    /// A timeout is separated from every other transport failure because it is the
    /// only one where waiting changes the outcome for a reason that is *not* the
    /// provider asking; it is also the one a user can fix by changing a setting.
    pub fn from_transport(error: &reqwest::Error, detail: String) -> Self {
        if error.is_timeout() {
            Failure::Timeout { detail }
        } else {
            Failure::Connection { detail }
        }
    }

    /// A provider that answered successfully with something unusable.
    pub fn malformed(detail: impl Into<String>) -> Self {
        Failure::Malformed {
            detail: detail.into(),
        }
    }

    /// The reason reported when the user stops a turn while it waits to retry.
    pub fn cancelled() -> Self {
        Failure::Cancelled
    }

    /// A stream that stopped before its terminator, with whatever already arrived.
    pub fn interrupted(detail: impl Into<String>, received_output: bool) -> Self {
        Failure::StreamInterrupted {
            detail: detail.into(),
            received_output,
        }
    }

    /// Whether re-issuing the same request could succeed.
    ///
    /// This is the rule the loops follow; `Retry-After` does *not* override it.
    /// A provider asking for longer than the harness will wait is still speaking
    /// transiently — the sub-agent caveat says so, and it is right — but the turn
    /// stops, because four more attempts inside the same exhausted window is the
    /// hammering the header exists to prevent.
    ///
    /// An interrupted stream is retryable **only while nothing reached the user**
    /// (`received_output: false`). That is the same line
    /// [`crate::stream::payload_failure`] draws for an in-stream provider error,
    /// and for the same reason: a `Connection reset by peer` that lands before the
    /// first delta lost nothing, so it is exactly as repeatable as the same error
    /// during `send()` — which is a [`Failure::Connection`] and has always been
    /// retried. Deciding by which side of the response headers the reset fell on
    /// made the outcome a timing accident. Once a delta has been forwarded, the
    /// partial reply is the user's and a second attempt would duplicate it.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Failure::RateLimited { .. }
                | Failure::ServerError { .. }
                | Failure::Connection { .. }
                | Failure::Timeout { .. }
                | Failure::StreamInterrupted {
                    received_output: false,
                    ..
                }
        )
    }

    /// What the user should do about it, or `None` when the message says enough.
    ///
    /// This is the part a bare `HTTP error 429: …` could not communicate: whether
    /// waiting helps, whether the key is wrong, or whether the conversation has to
    /// be compacted. A cancellation gets no advice: the user already knows.
    pub fn advice(&self) -> Option<&'static str> {
        match self {
            Failure::RateLimited { .. } => Some(
                "the provider is throttling this account, so waiting is what helps. Raise the \
                 budget with HARNESS_RETRY_ATTEMPTS / HARNESS_RETRY_MAX_WAIT_SECS, or switch \
                 model with /provider.",
            ),
            Failure::ServerError { .. } => Some(
                "the provider failed the request, not the harness. Trying again usually works; \
                 switch model with /provider if it keeps failing.",
            ),
            Failure::Timeout { .. } => Some(
                "the provider did not answer within the attempt timeout. Trying again usually \
                 works; a slow gateway is why the timeout exists.",
            ),
            Failure::Connection { .. } => Some(
                "the harness could not reach the provider at all. Check the base URL with \
                 /provider and the network.",
            ),
            Failure::ContextTooLong { .. } => Some(
                "the conversation no longer fits the model's context window, so retrying cannot \
                 help. Run /compact to summarise it, or start a new session with /new.",
            ),
            // A gateway that gates on the *client* rather than the key answers the
            // same `403` a bad credential does, and its body is the only thing that
            // tells them apart. Named separately because the advice is opposite:
            // changing the key cannot help, and the header can.
            Failure::Auth { body, .. } if body.contains("client_not_allowed") => Some(
                "the gateway admits only named clients and reads the `User-Agent` header to \
                 decide — the key was not the problem. Set `user_agent` in \
                 `.agents/config.toml` (or HARNESS_USER_AGENT for one run) to a client it \
                 admits, then retry.",
            ),
            // The same class of gateway rule, one setting further in: it answers only
            // streamed requests, so a non-streamed one-shot is refused before the
            // model is ever reached. The advice does not pretend a flag fixes it —
            // `/stream` is a session option and a one-shot is non-streaming by
            // construction.
            Failure::Auth { body, .. }
                if body.contains("batch_processing") || body.contains("stream=true") =>
            {
                Some(
                    "the gateway answers only streamed requests, and this one was sent whole. A \
                 session turn already streams (`/stream on`); a one-shot (/compact, /dream, \
                 /memorize) is non-streaming by construction, so it cannot run against a \
                 gateway with this rule.",
                )
            }
            Failure::Auth { .. } => Some(
                "the provider rejected the credentials, so retrying cannot help. Set the key for \
                 this provider (see /provider) and check what the key is allowed to reach.",
            ),
            Failure::NotFound { .. } => Some(
                "the provider has no such endpoint or model. Check the base URL and the model \
                 name with /provider, or pick another with /models.",
            ),
            Failure::Malformed { .. } => Some(
                "the provider answered but the reply could not be read. This is a harness/provider \
                 mismatch rather than a transient fault; /models and /provider confirm the model \
                 in use.",
            ),
            Failure::StreamInterrupted {
                received_output, ..
            } => Some(if *received_output {
                "the reply was cut off after it had already started rendering, so it is kept as \
                 partial output rather than retried — a second attempt would repeat what is \
                 already in the transcript. Ask again, or continue from here."
            } else {
                "the stream died before any output arrived, so nothing was lost. Ask again."
            }),
            Failure::Cancelled | Failure::Other { .. } => None,
        }
    }

    /// The message this failure is reported as.
    ///
    /// Kept in the historical `HTTP error {status}: {body}` shape — and, for a
    /// transport failure, the `Failed to send …` shape [`is_retryable_failure`]
    /// reads — because that text is what ends up in `TurnReport::failure`, in a
    /// sub-agent's `[stopped: …]` caveat, and in the tests that pin both.
    pub fn message(&self, request: &str) -> String {
        match self {
            Failure::Connection { detail } => format!("Failed to send {request}: {detail}"),
            Failure::Timeout { detail } => format!("Timed out sending {request}: {detail}"),
            Failure::Malformed { detail } => format!("Unreadable {request}: {}", detail),
            // The empty-stream branch carries [`STREAM_DIED_BEFORE_OUTPUT`] so
            // `is_retryable_failure` can tell it from a cut-off reply once this
            // has been flattened to a string; the reported shape stays the same.
            Failure::StreamInterrupted {
                detail,
                received_output: false,
            } => format!("Failed while reading {request}: {detail} ({STREAM_DIED_BEFORE_OUTPUT})"),
            Failure::StreamInterrupted { detail, .. } => {
                format!("Failed while reading {request}: {}", detail)
            }
            Failure::Cancelled => CANCELLED_WHILE_RETRYING.to_string(),
            Failure::RateLimited { body, .. }
            | Failure::ServerError { body, .. }
            | Failure::ContextTooLong { body, .. }
            | Failure::Auth { body, .. }
            | Failure::NotFound { body, .. }
            | Failure::Other { body, .. } => {
                let status = self.status().expect("these variants always carry a status");
                format!("HTTP error {}: {}", status, body)
            }
        }
    }

    /// The HTTP status behind the failure, when there was a response.
    pub fn status(&self) -> Option<reqwest::StatusCode> {
        let code = match self {
            Failure::RateLimited { .. } => 429,
            Failure::ServerError { status, .. }
            | Failure::ContextTooLong { status, .. }
            | Failure::Auth { status, .. }
            | Failure::NotFound { status, .. }
            | Failure::Other { status, .. } => *status,
            Failure::Connection { .. }
            | Failure::Timeout { .. }
            | Failure::Malformed { .. }
            | Failure::StreamInterrupted { .. }
            | Failure::Cancelled => return None,
        };
        reqwest::StatusCode::from_u16(code).ok()
    }

    /// The provider's own `Retry-After`, when this failure carried one.
    pub fn wait(&self) -> Option<Duration> {
        match self {
            Failure::RateLimited { wait, .. } | Failure::ServerError { wait, .. } => *wait,
            _ => None,
        }
    }
}

/// `429 Too Many Requests` and server errors are worth retrying; other client
/// errors (bad key, wrong URL, no such model) are not — retrying those only
/// delays the message the user needs.
///
/// [`Failure::is_retryable`] is the rule everything in this crate follows now;
/// this stays for callers that only have a status (`models::fetch_models`) and for
/// the tests that pin the set of statuses.
pub fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

/// Whether the provider is saying the request did not fit the context window.
///
/// The status is a plain `400`/`422`, which is also what a malformed field
/// returns, and the two need different advice: one is fixed by `/compact` and the
/// other by changing the request. There is no structured field every
/// OpenAI-compatible provider agrees on, so the body is read for the phrases they
/// actually use.
fn is_context_length_failure(body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    const PHRASES: [&str; 6] = [
        "context length",
        "context_length",
        "maximum context",
        "context window",
        "too many tokens",
        "reduce the length",
    ];
    PHRASES.iter().any(|phrase| body.contains(phrase))
}

/// Keeps a provider's error page from being dumped in full into the transcript.
pub fn clip_body(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.chars().count() <= ERROR_BODY_LIMIT {
        return trimmed.to_string();
    }
    let mut clipped: String = trimmed.chars().take(ERROR_BODY_LIMIT).collect();
    clipped.push_str("… (body truncated)");
    clipped
}

/// Exponential backoff for the given zero-based attempt.
pub fn retry_delay(attempt: usize) -> Duration {
    let factor = 1u64 << attempt.min(4);
    Duration::from_millis((RETRY_BASE_DELAY_MS * factor).min(RETRY_MAX_DELAY_MS))
}

/// The provider's `Retry-After` in seconds, for the failures a header can act on.
///
/// This keeps the difference between "no header" and "a header longer than the
/// harness will wait" visible, because the second one is the provider saying the
/// window is exhausted for longer than this turn can afford — a reason to stop
/// rather than to clamp and hammer.
///
/// There is deliberately **no** clamping variant any more: one used to exist, and
/// a caller that reached for it silently lost the ability to tell those two cases
/// apart, which is how a clamped two-minute demand became four more attempts
/// inside a shut window. Clamp at the point of waiting ([`wait_before_retry`]), not
/// at the point of reading.
pub fn retry_after_seconds(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let seconds: u64 = value.trim().parse().ok()?;
    (seconds != 0).then_some(seconds)
}

/// How long to wait before the next attempt: the provider's own instruction when
/// it gave one this can act on, the backoff schedule otherwise.
///
/// A provider that says how long to wait knows better than the schedule; that is
/// the whole point of the header. `max_wait` is only the ceiling applied to that
/// instruction — `None` means "no ceiling", the opt-in for a caller that wants the
/// provider's full demand. This chooses a duration; it does not decide whether to
/// retry at all (see [`Failure::is_retryable`]).
pub fn wait_before_retry(
    headers: Option<&reqwest::header::HeaderMap>,
    attempt: usize,
    max_wait: Option<Duration>,
) -> Duration {
    headers
        .and_then(|headers| retry_after_seconds(headers))
        .map(Duration::from_secs)
        .map(|wait| max_wait.map_or(wait, |max| wait.min(max)))
        .unwrap_or_else(|| retry_delay(attempt))
}

/// Whether a failure string describes something that may succeed on a new
/// attempt: a rate limit, a server error, a connection failure, a timeout, or a
/// stream that died before any output arrived.
///
/// The turn reports a provider failure as text, so this reads the same
/// `HTTP error {status}: …` / `Failed to send chat request: …` /
/// `Timed out sending chat request: …` shapes those call sites build — they are
/// the shape [`Failure::message`] produces. It exists so a *delegation* can tell
/// the parent model whether re-issuing the same call is worth trying, instead of
/// leaving a `429` looking like a permanent dead end.
///
/// This is a second reader of the same distinction [`Failure`] carries, and it
/// stays because a `SubagentReport` has already flattened the failure to a string
/// by the time it is read. Keep the two in step: a new failure shape here needs a
/// [`Failure`] variant there.
pub fn is_retryable_failure(message: &str) -> bool {
    if message.starts_with("Failed to send chat request")
        || message.starts_with("Failed to send responses request")
        || message.starts_with("Timed out sending")
    {
        return true;
    }
    // A stream that died before its first delta lost nothing, so it is worth
    // another attempt; a cut-off reply is not, because its deltas are shown. It is
    // a marker rather than a prefix, because one spelling ("Failed while reading
    // …") covers both branches. `received_output` is the same distinction
    // [`Failure::is_retryable`] acts on, carried across the flattening to a string.
    if message.contains(STREAM_DIED_BEFORE_OUTPUT) {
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
        headers.insert(reqwest::header::RETRY_AFTER, retry_after.parse().unwrap());
        headers
    }

    #[test]
    fn retry_after_is_honoured_and_clamped() {
        let max_wait = Some(Duration::from_secs(15));
        assert_eq!(
            wait_before_retry(Some(&headers("2")), 0, max_wait),
            Duration::from_secs(2)
        );
        // Clamped, so an hour-long demand cannot hang an interactive turn.
        assert_eq!(
            wait_before_retry(Some(&headers("3600")), 0, max_wait),
            Duration::from_secs(15)
        );
        // `None` is "no clamp": a caller that asked for patience gets it.
        assert_eq!(
            wait_before_retry(Some(&headers("3600")), 0, None),
            Duration::from_secs(3_600)
        );
    }

    /// The raw seconds are what a caller needs to tell "no header" from "longer than
    /// I will wait"; the clamp belongs at the wait, not at the read. A clamping
    /// variant of this function used to exist and hid exactly that difference.
    #[test]
    fn retry_after_seconds_keeps_the_provider_own_number() {
        assert_eq!(retry_after_seconds(&headers("2")), Some(2));
        assert_eq!(retry_after_seconds(&headers("3600")), Some(3_600));
        assert_eq!(retry_after_seconds(&headers("0")), None);
        assert_eq!(
            retry_after_seconds(&headers("Wed, 21 Oct 2015 07:28:00 GMT")),
            None
        );
        assert_eq!(
            retry_after_seconds(&reqwest::header::HeaderMap::new()),
            None
        );
    }

    #[test]
    fn zero_and_non_numeric_retry_after_fall_back_to_the_schedule() {
        // `0` is ignored so an instant provider is not hammered in a tight loop.
        assert_eq!(retry_after_seconds(&headers("0")), None);
        // The HTTP-date form is not honoured: a skewed clock is worse than backoff.
        assert_eq!(
            retry_after_seconds(&headers("Wed, 21 Oct 2015 07:28:00 GMT")),
            None
        );
        assert_eq!(
            retry_after_seconds(&reqwest::header::HeaderMap::new()),
            None
        );
        // …and the schedule is what the wait falls back to in each of those cases.
        let max_wait = Some(Duration::from_secs(15));
        assert_eq!(
            wait_before_retry(Some(&headers("0")), 1, max_wait),
            Duration::from_millis(2_000)
        );
    }

    #[test]
    fn a_header_beats_the_schedule_and_absence_falls_back() {
        let max_wait = Some(Duration::from_secs(15));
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

    /// The classification the loops act on. A `429` and a `500` are both
    /// retryable but are *not* the same failure — one means "slow down", the other
    /// "the provider broke" — and a `400` is only worth explaining when its body
    /// blames the context window.
    #[test]
    fn statuses_map_to_the_failure_they_actually_are() {
        use reqwest::StatusCode;

        let wait = Some(Duration::from_secs(5));
        let limited = Failure::from_status(StatusCode::TOO_MANY_REQUESTS, "slow down".into(), wait);
        assert!(matches!(limited, Failure::RateLimited { .. }));
        assert!(limited.is_retryable());
        assert_eq!(limited.wait(), wait);
        assert!(
            limited
                .advice()
                .is_some_and(|advice| advice.contains("/provider"))
        );

        let broken = Failure::from_status(StatusCode::SERVICE_UNAVAILABLE, "busy".into(), None);
        assert!(matches!(broken, Failure::ServerError { status: 503, .. }));
        assert!(broken.is_retryable());
        assert_eq!(broken.status(), Some(StatusCode::SERVICE_UNAVAILABLE));

        let auth = Failure::from_status(StatusCode::UNAUTHORIZED, "bad key".into(), None);
        assert!(matches!(auth, Failure::Auth { status: 401, .. }));
        assert!(!auth.is_retryable(), "a bad key must not be retried");

        let missing = Failure::from_status(StatusCode::NOT_FOUND, "no model".into(), None);
        assert!(matches!(missing, Failure::NotFound { .. }));
        assert!(!missing.is_retryable());

        // A `400` whose body blames the context window gets its own advice; a
        // plain `400` gets none, because nothing about it is predictable.
        let long = Failure::from_status(
            StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"This model's maximum context length is 8192 tokens"}}"#.into(),
            None,
        );
        assert!(matches!(long, Failure::ContextTooLong { status: 400, .. }));
        assert!(!long.is_retryable());
        assert!(
            long.advice()
                .is_some_and(|advice| advice.contains("/compact"))
        );

        let bad_request =
            Failure::from_status(StatusCode::BAD_REQUEST, "invalid field".into(), None);
        assert!(matches!(bad_request, Failure::Other { status: 400, .. }));
        assert!(!bad_request.is_retryable());
        assert_eq!(bad_request.advice(), None);
    }

    /// A gateway that gates on *who is calling* answers the same `403` a bad key
    /// does, so the body is the only thing that tells them apart — and the advice
    /// has to disagree with the credential advice, because a new key cannot fix a
    /// header. Both gateways in the wild are pinned here.
    #[test]
    fn a_client_side_403_gets_advice_about_the_header_not_the_key() {
        use reqwest::StatusCode;

        let client_gate = Failure::from_status(
            StatusCode::FORBIDDEN,
            r#"{"error":{"code":"client_not_allowed","message":"Error error error"}}"#.into(),
            None,
        );
        assert!(matches!(client_gate, Failure::Auth { status: 403, .. }));
        let advice = client_gate
            .advice()
            .expect("a gated 403 is worth explaining");
        assert!(advice.contains("user_agent"), "{advice}");
        assert!(advice.contains("HARNESS_USER_AGENT"), "{advice}");
        assert!(!advice.contains("Set the key"), "{advice}");

        let stream_gate = Failure::from_status(
            StatusCode::FORBIDDEN,
            r#"{"error":{"code":"batch_processing_not_allowed","message":"Error error error"}}"#
                .into(),
            None,
        );
        assert!(matches!(stream_gate, Failure::Auth { .. }));
        let advice = stream_gate
            .advice()
            .expect("a stream-only 403 is worth explaining");
        assert!(advice.contains("/stream on"), "{advice}");

        // An ordinary 401 keeps the credential advice: a missing key must never be
        // reported as a header problem.
        let bad_key =
            Failure::from_status(StatusCode::UNAUTHORIZED, "invalid api key".into(), None);
        let advice = bad_key.advice().expect("a bad key is worth explaining");
        assert!(advice.contains("Set the key"), "{advice}");
    }

    /// The message shape is what `TurnReport::failure`, a sub-agent's
    /// `[stopped: …]` caveat and `is_retryable_failure` all read, so the
    /// classification must not change it.
    #[test]
    fn every_failure_reports_the_historical_message_shape() {
        let status = |code: u16, body: &str| {
            Failure::from_status(
                reqwest::StatusCode::from_u16(code).unwrap(),
                body.to_string(),
                None,
            )
            .message("chat request")
        };
        assert_eq!(
            status(429, "slow down"),
            "HTTP error 429 Too Many Requests: slow down"
        );
        assert_eq!(status(401, "nope"), "HTTP error 401 Unauthorized: nope");

        // A long body is clipped here, once, rather than at each call site.
        let long = status(500, &"x".repeat(2_000));
        assert!(long.contains("(body truncated)"), "{long}");
        assert!(
            long.chars().count() < 600,
            "the body must not be dumped: {long}"
        );

        assert_eq!(
            Failure::Timeout {
                detail: "nothing for 600s".into()
            }
            .message("chat request"),
            "Timed out sending chat request: nothing for 600s"
        );
        assert_eq!(
            Failure::Connection {
                detail: "refused".into()
            }
            .message("chat request"),
            "Failed to send chat request: refused"
        );
        assert_eq!(
            Failure::cancelled().message("chat request"),
            "cancelled by the user while waiting to retry the model request"
        );
    }

    /// Retrying is decided by the failure, not by whether the provider asked for
    /// patience: an interrupted stream is retried only while **nothing** has
    /// reached the user, because after that its deltas are already in the
    /// transcript.
    #[test]
    fn only_a_response_that_can_be_reissued_is_retryable() {
        assert!(
            Failure::Timeout {
                detail: String::new()
            }
            .is_retryable()
        );
        assert!(
            Failure::Connection {
                detail: String::new()
            }
            .is_retryable()
        );
        assert!(!Failure::malformed("bad json").is_retryable());
        // A stream that died before its first delta lost nothing, so it is as
        // re-issuable as the same error during `send` — which is a `Connection`
        // and has always been retried. Deciding this by which side of the
        // response headers the reset fell on made the outcome a timing accident.
        assert!(Failure::interrupted("dropped", false).is_retryable());
        assert!(!Failure::interrupted("dropped", true).is_retryable());
        assert!(!Failure::cancelled().is_retryable());

        // The two stream-interruption advices differ: one says nothing was lost.
        let partial = Failure::interrupted("dropped", true).advice().unwrap();
        let empty = Failure::interrupted("dropped", false).advice().unwrap();
        assert_ne!(partial, empty);
        assert!(empty.contains("nothing was lost"));
    }

    /// The string forms the turn actually produces, so the parent model can be
    /// told whether re-issuing a delegation is worth it.
    #[test]
    fn only_transient_failures_are_worth_another_attempt() {
        assert!(is_retryable_failure(
            "HTTP error 429 Too Many Requests: {\"status\":429}"
        ));
        assert!(is_retryable_failure(
            "HTTP error 503 Service Unavailable: busy"
        ));
        assert!(is_retryable_failure(
            "Failed to send chat request: error sending request for url"
        ));
        // A bad key or a wrong model is permanent: retrying it wastes a turn.
        assert!(!is_retryable_failure("HTTP error 401 Unauthorized: no key"));
        assert!(!is_retryable_failure(
            "HTTP error 404 Not Found: no such model"
        ));
        assert!(!is_retryable_failure("response has no choice"));
        assert!(!is_retryable_failure("HTTP error 4290 nonsense"));

        // A timeout is the shape `Failure::Timeout` produces, and it is worth
        // another attempt; a cut-off stream is not, because its deltas are shown.
        assert!(is_retryable_failure(
            "Timed out sending chat request: nothing for 600s"
        ));
        assert!(!is_retryable_failure(
            "Failed while reading chat request: connection closed"
        ));
        assert!(!is_retryable_failure(
            "Unreadable chat request: Failed to parse JSON response"
        ));

        // A stream that died **before any delta** reads as the same
        // `Failed while reading …` prefix, so the marker is what tells the two
        // apart after the failure was flattened to a string. Both directions are
        // pinned, because getting this wrong makes the parent model either give up
        // on recoverable work or re-issue a call whose answer it already has.
        let empty = Failure::interrupted("connection reset", false).message("chat request");
        assert!(
            is_retryable_failure(&empty),
            "an empty stream lost nothing and is worth another attempt: {empty}"
        );
        let partial = Failure::interrupted("connection reset", true).message("chat request");
        assert!(
            !is_retryable_failure(&partial),
            "a cut-off reply must not be re-issued: {partial}"
        );
    }
}
