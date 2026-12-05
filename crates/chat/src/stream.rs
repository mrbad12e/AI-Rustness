//! Sending requests and decoding JSON or SSE responses.

use std::time::Duration;

use chat_protocol::{ChatObserver, SessionOptions, ToolCall, FunctionCall};

use crate::cancel::CancelToken;
use crate::retry::{is_retryable_status, retry_delay, wait_before_retry};
use crate::wire::{ChatResponse, ChatResponseMessage, StreamChunk};

/// Which blocks were already delivered through streaming deltas.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct StreamedOutput {
    pub(crate) assistant: bool,
    pub(crate) reasoning: bool,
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
/// Only the parts that can safely be repeated are repeated: a connection
/// failure, a timeout, `429`, and `5xx` (see [`crate::retry`]). Once the
/// response body has started streaming, a failure is returned instead of
/// retried — deltas for the abandoned attempt were already forwarded to the
/// observer, so a second attempt would duplicate them in the transcript.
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
) -> Result<(ChatResponseMessage, StreamedOutput), String>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    let max_attempts = options.effective_retry_attempts();
    let max_wait = Duration::from_secs(options.effective_retry_max_wait_secs());
    let mut last_error = String::from("chat request failed");

    for attempt in 0..max_attempts {
        let response = match build().send().await {
            Ok(response) => response,
            Err(error) => {
                last_error = format!("Failed to send chat request: {}", describe_error(&error));
                if attempt + 1 < max_attempts {
                    let delay = retry_delay(attempt);
                    observer.info(&format!(
                        "{} — retrying in {}s (attempt {}/{max_attempts})",
                        last_error,
                        delay.as_secs_f32().round() as u64,
                        attempt + 1
                    ));
                    if wait_or_cancel(delay, cancel).await {
                        return Err(cancelled());
                    }
                }
                continue;
            }
        };

        let status = response.status();
        if !status.is_success() {
            let wait = wait_before_retry(Some(response.headers()), attempt, max_wait);
            let body = response.text().await.unwrap_or_default();
            last_error = format!("HTTP error {}: {}", status, body);
            if is_retryable_status(status) && attempt + 1 < max_attempts {
                observer.info(&format!(
                    "{} — retrying in {}s (attempt {}/{max_attempts})",
                    status,
                    wait.as_secs(),
                    attempt + 1
                ));
                if wait_or_cancel(wait, cancel).await {
                    return Err(cancelled());
                }
                continue;
            }
            return Err(last_error);
        }

        return read_response(response, stream, thinking, observer).await;
    }

    Err(last_error)
}

/// The reason reported when the user stops a turn while it is waiting to retry.
fn cancelled() -> String {
    CANCELLED_WHILE_RETRYING.to_string()
}

/// Reported to the user *and* carried in `TurnReport::failure`, so a delegation
/// that stopped this way can distinguish an interruption from a provider error.
pub(crate) const CANCELLED_WHILE_RETRYING: &str =
    "cancelled by the user while waiting to retry the model request";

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

/// Decodes a successful response: SSE when the provider honoured `stream`, and
/// ordinary JSON when it did not.
async fn read_response(
    mut response: reqwest::Response,
    stream: bool,
    thinking: bool,
    observer: &mut dyn ChatObserver,
) -> Result<(ChatResponseMessage, StreamedOutput), String> {
    let event_stream = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/event-stream"));

    if stream && event_stream {
        return read_stream(&mut response, thinking, observer).await;
    }

    // Servers that ignore `stream: true` still return ordinary JSON; parsing
    // the body keeps those providers working.
    let body = response
        .text()
        .await
        .map_err(|error| format!("Failed to read chat response: {}", describe_error(&error)))?;
    let parsed = serde_json::from_str::<ChatResponse>(&body).map_err(|error| {
        format!(
            "Failed to parse JSON response: {}\nRaw body: {}",
            describe_error(&error),
            body
        )
    })?;
    let message = parsed
        .choices
        .into_iter()
        .next()
        .map(|choice| choice.message)
        .ok_or_else(|| "response has no choice".to_string())?;
    Ok((message, StreamedOutput::default()))
}

/// Reads an OpenAI-compatible SSE stream, forwarding deltas as they arrive and
/// accumulating the complete message for persistence/replay.
async fn read_stream(
    response: &mut reqwest::Response,
    thinking: bool,
    observer: &mut dyn ChatObserver,
) -> Result<(ChatResponseMessage, StreamedOutput), String> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let mut streamed = false;
    let mut saw_reasoning = false;

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Failed while reading stream: {}", describe_error(&error)))?
    {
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
                observer,
            )?;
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
            observer,
        )?;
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
        },
    ))
}

/// Apply a single SSE line from the stream.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_stream_line(
    line: &str,
    thinking: bool,
    content: &mut String,
    reasoning: &mut String,
    tool_calls: &mut Vec<ToolCall>,
    streamed: &mut bool,
    saw_reasoning: &mut bool,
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