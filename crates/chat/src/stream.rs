//! Sending requests and decoding JSON or SSE responses.

use std::time::Duration;

use chat_protocol::{ChatObserver, SessionOptions, TokenUsage, ToolCall, FunctionCall};

use crate::cancel::CancelToken;
use crate::retry::{retry_after_seconds, wait_before_retry, Failure};
use crate::wire::{ChatResponse, ChatResponseMessage, StreamChunk};

/// Which blocks were already delivered through streaming deltas, and what the
/// provider said the request cost.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct StreamedOutput {
    pub(crate) assistant: bool,
    pub(crate) reasoning: bool,
    /// Provider-reported tokens, or `None` when it sent no `usage` object.
    pub(crate) usage: Option<TokenUsage>,
}

/// Render the full std::error::Error chain, including source errors.
/// Shows the outer error message plus every cause, separated by newlines.
fn describe_error(error: &(dyn std::error::Error + 'static)) -> String {
    let mut out = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        out.push_str(&format!("\n  caused by: {cause}"));
        source = cause.source();
    }
    out
}

/// Format a Value for display in error messages (without trying to treat it as Error).
fn format_value(error: &serde_json::Value) -> String {
    match error {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => {
            // Trim surrounding quotes for display
            s.trim_matches('"').to_string()
        }
        serde_json::Value::Array(arr) => {
            let items: Vec<String> = arr.iter().take(3).map(format_value).collect();
            if arr.len() > 3 {
                format!("[{}, ...]", items.join(", "))
            } else {
                format!("[{}]", items.join(", "))
            }
        }
        serde_json::Value::Object(obj) => {
            let keys: Vec<String> = obj.keys().take(3).cloned().collect();
            if obj.keys().len() > 3 {
                format!("{{{}, ...}}", keys.join(", "))
            } else {
                format!(
                    "{{{}}}",
                    keys.iter()
                        .map(|k| format!("{}: {}", k, format_value(&obj[k])))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        }
    }
}

/// How many times one chat request is attempted before giving up.
///
/// The number lives in `SessionOptions` now (default
/// `chat_protocol::DEFAULT_RETRY_ATTEMPTS`, five), because the right budget
/// depends on the provider's rate limit and not on this code: five attempts over
/// the ~15s that `crate::retry`'s backoff spans can cross a per-minute window,
/// which three sub-second attempts could not. The schedule and the
/// `Retry-After` clamp are in [`crate::retry`] and
/// [`SessionOptions::effective_retry_max_wait_secs`].

/// Sends one chat request and returns the assembled message plus which blocks
/// were already delivered through streaming deltas.
///
/// The request is built by `build` rather than taken ready-made so it can be
/// re-issued on a retry: `RequestBuilder` cannot be cloned by this build of
/// reqwest (no `clone` feature), and rebuilding a small JSON body is cheaper
/// than widening the dependency's feature set for it. Retrying is why the
/// budget is a parameter at all: `options` carries the attempt count and the
/// `Retry-After` clamp (see `SessionOptions::effective_retry_attempts`).
///
/// Only what can safely be repeated is repeated ([`Failure::is_retryable`]): a
/// connection failure, a timeout, `429`, and `5xx`. Once the response body has
/// started streaming, a failure is returned instead of retried — deltas for the
/// abandoned attempt were already forwarded to the observer, so a second attempt
/// would duplicate them in the transcript.
///
/// Every attempt is bounded twice, because the failure worth defending against is
/// silence rather than slowness: the response must *start* within
/// `request_timeout_secs`, and a stream must deliver its next chunk within the
/// same bound. Without either, a half-open connection hung the turn with no error
/// to retry and nothing to show — the worst outcome, since a `429` at least says
/// what happened.
///
/// A wait is interruptible: `cancel` is tested before and during every backoff
/// sleep. Without that, "retry a few more times" and "Esc stops the turn" would
/// be in direct conflict, because the turn only otherwise checks the token at
/// tool boundaries — so a wide budget would leave the user watching a frozen
/// screen with no way out.
pub(crate) async fn send_request<F>(
    build: F,
    stream: bool,
    thinking: bool,
    observer: &mut dyn ChatObserver,
    options: &SessionOptions,
    cancel: &CancelToken,
) -> Result<(ChatResponseMessage, StreamedOutput), Failure>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    let max_attempts = options.effective_retry_attempts();
    let max_wait = options
        .effective_retry_max_wait_secs()
        .map(Duration::from_secs);
    let attempt_timeout = options.effective_request_timeout_secs().map(Duration::from_secs);
    let mut last_error = Failure::Connection {
        detail: "chat request failed".to_string(),
    };

    for attempt in 0..max_attempts {
        let sent = match attempt_timeout {
            // Bounding `send` and not just the read is the point: a provider that
            // accepts the connection and then never answers is the case a
            // read-side timeout cannot catch.
            Some(limit) => match tokio::time::timeout(limit, build().send()).await {
                Ok(result) => result,
                Err(_) => {
                    last_error = Failure::Timeout {
                        detail: format!(
                            "no response within {}s (HARNESS_REQUEST_TIMEOUT_SECS)",
                            limit.as_secs()
                        ),
                    };
                    if let Some(done) =
                        back_off(&last_error, attempt, max_attempts, max_wait, observer, cancel)
                            .await
                    {
                        return Err(done);
                    }
                    continue;
                }
            },
            None => build().send().await,
        };

        let response = match sent {
            Ok(response) => response,
            Err(error) => {
                last_error = Failure::from_transport(&error, describe_error(&error));
                if let Some(done) =
                    back_off(&last_error, attempt, max_attempts, max_wait, observer, cancel).await
                {
                    return Err(done);
                }
                continue;
            }
        };

        let status = response.status();
        if !status.is_success() {
            let wait = retry_after_seconds(response.headers()).map(Duration::from_secs);
            let body = response.text().await.unwrap_or_default();
            last_error = Failure::from_status(status, body, wait);
            // The harness's patience, applied before the attempt budget: a provider
            // asking for longer than the clamp will not be ready inside this turn,
            // so four more attempts at `max_wait` each only hammer a window that is
            // still shut. Stopping is the honest answer and `advice()` explains it;
            // the failure stays `is_retryable`, so a delegation still reads it as
            // "trying later could work".
            if let Some(asked) = last_error.wait() {
                if let Some(max) = max_wait {
                    if asked > max {
                        observer.warning(&format!(
                            "the provider asked to wait {}s before retrying, longer than this \
                             session will wait ({}s)",
                            asked.as_secs(),
                            max.as_secs()
                        ));
                        return Err(last_error);
                    }
                }
            }
            if let Some(done) =
                back_off(&last_error, attempt, max_attempts, max_wait, observer, cancel).await
            {
                return Err(done);
            }
            continue;
        }

        return read_response(response, stream, thinking, observer, attempt_timeout).await;
    }

    Err(last_error)
}

/// Waits before the next attempt, or reports the failure if there is no next one.
///
/// Returns `Some(failure)` when the loop must stop: the failure is not retryable,
/// the budget is spent, or the user cancelled during the wait. `None` means the
/// caller should try again.
async fn back_off(
    failure: &Failure,
    attempt: usize,
    max_attempts: usize,
    max_wait: Option<Duration>,
    observer: &mut dyn ChatObserver,
    cancel: &CancelToken,
) -> Option<Failure> {
    if !failure.is_retryable() || attempt + 1 >= max_attempts {
        return Some(failure.clone());
    }
    // The provider's own instruction wins over the schedule (it knows when its
    // window reopens); the schedule is only the fallback. A wait longer than
    // `max_wait` never reaches here — the call site stopped the turn instead.
    let delay = failure
        .wait()
        .map(|wait| max_wait.map_or(wait, |max| wait.min(max)))
        .unwrap_or_else(|| wait_before_retry(None, attempt, max_wait));
    observer.info(&format!(
        "{} — retrying in {}s (attempt {}/{max_attempts})",
        failure.message("chat request"),
        delay.as_secs_f32().round() as u64,
        attempt + 1
    ));
    if wait_or_cancel(delay, cancel).await {
        return Some(Failure::cancelled());
    }
    None
}

/// Sleeps for `delay`, returning `true` if the turn was cancelled meanwhile.
///
/// The sleep is cut short rather than merely followed by a check, so a 15s
/// `Retry-After` does not keep Esc waiting 15s.
async fn wait_or_cancel(delay: Duration, cancel: &CancelToken) -> bool {
    let deadline = tokio::time::Instant::now() + delay;
    while tokio::time::Instant::now() < deadline {
        if cancel.is_cancelled() {
            return true;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        // Poll the token often enough that a cancellation is felt promptly,
        // without busy-waiting on a long wait.
        tokio::time::sleep(remaining.min(CANCEL_POLL_INTERVAL)).await;
    }
    cancel.is_cancelled()
}

/// How often a waiting request re-checks the cancel token.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Waits for `future` at most `limit`, turning a stall into a describable reason.
///
/// `Err` is the stall (the string says so, with the number the user would change);
/// `Ok` is the future's own result. Bounding the *await* rather than the whole
/// request is what catches a provider that accepted the connection and then went
/// quiet, which no `reqwest` client-level timeout distinguishes from slow work.
async fn read_with_timeout<F, T>(
    limit: Option<Duration>,
    future: F,
) -> Result<Result<T, reqwest::Error>, String>
where
    F: std::future::Future<Output = Result<T, reqwest::Error>>,
{
    match limit {
        Some(limit) => match tokio::time::timeout(limit, future).await {
            Ok(result) => Ok(result),
            Err(_) => Err(format!(
                "the provider sent nothing for {}s (HARNESS_REQUEST_TIMEOUT_SECS)",
                limit.as_secs()
            )),
        },
        None => Ok(future.await),
    }
}

/// Decodes a successful response: SSE when the provider honoured `stream`, and
/// ordinary JSON when it did not.
///
/// `attempt_timeout` bounds *silence* through the read as well, not just through
/// the send: a provider that answers `200`, streams two deltas and then stops
/// sending is the same hang as one that never answers, and it is the one a user is
/// most likely to mistake for "the model is still thinking".
async fn read_response(
    mut response: reqwest::Response,
    stream: bool,
    thinking: bool,
    observer: &mut dyn ChatObserver,
    attempt_timeout: Option<Duration>,
) -> Result<(ChatResponseMessage, StreamedOutput), Failure> {
    let event_stream = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/event-stream"));

    if stream && event_stream {
        return read_stream(&mut response, thinking, observer, attempt_timeout).await;
    }

    // Servers that ignore `stream: true` still return ordinary JSON; parsing
    // the body keeps those providers working.
    let body = match read_body(response, attempt_timeout).await {
        Ok(body) => body,
        Err(failure) => return Err(failure),
    };
    let parsed = serde_json::from_str::<ChatResponse>(&body).map_err(|error| {
        Failure::malformed(format!(
            "Failed to parse JSON response: {}\nRaw body: {}",
            describe_error(&error),
            body
        ))
    })?;
    let message = parsed
        .choices
        .into_iter()
        .next()
        .map(|choice| choice.message)
        .ok_or_else(|| Failure::malformed("response has no choice"))?;
    Ok((
        message,
        StreamedOutput {
            usage: parsed.usage.map(|usage| usage.to_usage()),
            ..StreamedOutput::default()
        },
    ))
}

/// Reads a whole (non-streamed) body under the same silence bound.
///
/// Takes the response by value because `Response::text` consumes it (`text(self)`,
/// not `&self`); the streaming path keeps the `&mut` borrow instead, and the two
/// are alternative branches of `read_response`.
async fn read_body(
    response: reqwest::Response,
    attempt_timeout: Option<Duration>,
) -> Result<String, Failure> {
    read_with_timeout(attempt_timeout, response.text())
        .await
        .map_err(|detail| Failure::interrupted(detail, false))?
        .map_err(|error| {
            Failure::interrupted(
                format!("Failed to read chat response: {}", describe_error(&error)),
                false,
            )
        })
}

/// Reads an OpenAI-compatible SSE stream, forwarding deltas as they arrive and
/// accumulating the complete message for persistence/replay.
///
/// Every await on a chunk is bounded by `attempt_timeout`, so a stream that stalls
/// is reported as an interrupted reply instead of holding the turn forever. A
/// failure here is *never* retried — the deltas already forwarded are the user's,
/// and a second attempt would print them again — which is why the classification
/// carries `received_output` rather than just "it broke".
async fn read_stream(
    response: &mut reqwest::Response,
    thinking: bool,
    observer: &mut dyn ChatObserver,
    attempt_timeout: Option<Duration>,
) -> Result<(ChatResponseMessage, StreamedOutput), Failure> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let mut streamed = false;
    let mut saw_reasoning = false;
    // Streaming providers report the counts once, in a final chunk with an empty
    // `choices` array. Kept across chunks because that chunk may arrive before or
    // after the last delta.
    let mut usage: Option<TokenUsage> = None;

    loop {
        let next = read_with_timeout(attempt_timeout, response.chunk())
            .await
            .map_err(|detail| Failure::interrupted(detail, streamed || saw_reasoning))?;
        let chunk = match next {
            Ok(chunk) => chunk,
            // A transport failure mid-stream. Retrying would duplicate the deltas
            // already shown, so it is reported with what arrived.
            Err(error) => {
                return Err(Failure::interrupted(
                    describe_error(&error),
                    streamed || saw_reasoning,
                ))
            }
        };
        let Some(chunk) = chunk else {
            // End of stream. A compliant server sent `[DONE]` first; a stream that
            // just stops is treated the same way, because the two are
            // indistinguishable once the body is exhausted. What the caller gets is
            // whatever deltas arrived, which is why a partial reply is never
            // silently merged with a retry.
            break;
        };

        buffer.extend_from_slice(&chunk);
        while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=position).collect();
            let line = String::from_utf8_lossy(&line);
            apply_stream_line(
                line.trim_end_matches(['\r', '\n']),
                thinking,
                &mut content,
                &mut reasoning,
                &mut tool_calls,
                &mut streamed,
                &mut saw_reasoning,
                &mut usage,
                observer,
            )
            // A chunk that will not parse is the provider's fault and retrying the
            // same bytes cannot fix it.
            .map_err(|detail| Failure::malformed(detail))?;
        }
    }

    // A compliant server terminates every event with a newline, but a final
    // unterminated line should still be processed.
    if !buffer.is_empty() {
        let line = String::from_utf8_lossy(&buffer);
        apply_stream_line(
            line.trim_end_matches(['\r', '\n']),
            thinking,
            &mut content,
            &mut reasoning,
            &mut tool_calls,
            &mut streamed,
            &mut saw_reasoning,
            &mut usage,
            observer,
        )
        .map_err(|detail| Failure::malformed(detail))?;
    }

    if saw_reasoning {
        observer.thinking_end();
    }
    if streamed {
        observer.assistant_end();
    }

    let mut final_calls = Vec::with_capacity(tool_calls.len());
    for (index, mut call) in tool_calls.into_iter().enumerate() {
        if call.id.is_empty() {
            call.id = format!("call_{}", index);
        }
        if call.type_field.is_empty() {
            call.type_field = "function".to_string();
        }
        final_calls.push(call);
    }

    Ok((
        ChatResponseMessage {
            content: (!content.is_empty()).then_some(content),
            tool_calls: final_calls,
            refusal: None,
            role: "assistant".to_string(),
            reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
        },
        StreamedOutput {
            assistant: streamed,
            reasoning: saw_reasoning,
            usage,
        },
    ))
}

/// Apply a single SSE line from the stream.
///
/// `usage` is an in/out slot because the counts usually arrive in their own
/// final chunk, after the deltas: taking it by `&mut` means a caller reads one
/// value at the end instead of having to remember whether the last chunk it saw
/// carried them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_stream_line(
    line: &str,
    thinking: bool,
    content: &mut String,
    reasoning: &mut String,
    tool_calls: &mut Vec<ToolCall>,
    streamed: &mut bool,
    saw_reasoning: &mut bool,
    usage: &mut Option<TokenUsage>,
    observer: &mut dyn ChatObserver,
) -> Result<(), String> {
    if line.is_empty() || line.starts_with(':') {
        return Ok(());
    }
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(());
    };
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return Ok(());
    }

    let chunk: StreamChunk = serde_json::from_str(data).map_err(|error| {
        let msg = format!("Failed to parse stream chunk: {}", describe_error(&error));
        // Also include the raw data preview for debugging
        let preview: String = data.chars().take(200).collect();
        format!("{}\n{}", msg, preview)
    })?;
    if let Some(error) = chunk.error {
        // chunk.error is a serde_json::Value, not a std::error::Error
        // Convert it to a string description
        let error_str = format_value(&error);
        return Err(format!("Stream returned an error: {}", error_str));
    }

    // Keep the last reported counts. A provider that sends them per chunk (some
    // gateways repeat a running total) must not have them summed, which is why
    // this replaces rather than merges.
    if let Some(reported) = chunk.usage {
        let reported = reported.to_usage();
        if reported.is_reported() {
            *usage = Some(reported);
        }
    }

    for choice in chunk.choices {
        let delta = choice.delta;
        if let Some(reasoning_delta) = delta.reasoning_content.filter(|text| !text.is_empty()) {
            reasoning.push_str(&reasoning_delta);
            if thinking {
                *saw_reasoning = true;
                observer.thinking_delta(&reasoning_delta);
            }
        }
        if let Some(content_delta) = delta.content.filter(|text| !text.is_empty()) {
            content.push_str(&content_delta);
            *streamed = true;
            observer.assistant_delta(&content_delta);
        }
        for call in delta.tool_calls {
            while tool_calls.len() <= call.index {
                tool_calls.push(ToolCall {
                    id: String::new(),
                    type_field: "function".to_string(),
                    function: FunctionCall {
                        name: String::new(),
                        arguments: String::new(),
                    },
                });
            }
            let entry = &mut tool_calls[call.index];
            if let Some(id) = call.id.filter(|id| !id.is_empty()) {
                entry.id = id;
            }
            if let Some(kind) = call.type_field.filter(|kind| !kind.is_empty()) {
                entry.type_field = kind;
            }
            if let Some(function) = call.function {
                if let Some(name) = function.name {
                    entry.function.name.push_str(&name);
                }
                if let Some(arguments) = function.arguments {
                    entry.function.arguments.push_str(&arguments);
                }
            }
        }
    }

    Ok(())
}