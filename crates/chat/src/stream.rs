//! Sending requests and decoding JSON or SSE responses.

use chat_protocol::{ChatObserver, FunctionCall, ToolCall};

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
/// Five, not the three the `/models` fetch uses. Measured on a free NIM tier,
/// three attempts were useless: with a 250ms base they all landed inside 750ms,
/// so a per-minute budget — which resets once per 1.5s at 40 RPM — billed all
/// three against the same window and every attempt failed. The schedule below
/// spreads the attempts over ~15s instead, which can cross a window boundary.
const MAX_ATTEMPTS: usize = 5;

/// Exponential backoff between attempts, capped so the whole retry budget stays
/// usable inside an interactive turn: 1s + 2s + 4s + 8s ≈ 15s worst case.
const RETRY_BASE_DELAY_MS: u64 = 1_000;
const RETRY_MAX_DELAY_MS: u64 = 8_000;

/// The longest `Retry-After` this will honour.
///
/// A provider may ask for the rest of the minute; obeying that is the point of
/// the header. A provider that asks for an hour is asking to hang an
/// interactive turn, so the wait is clamped and the next attempt may fail —
/// which is better than a frozen UI and is what `TurnReport::failure` reports.
const RETRY_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// `429 Too Many Requests` and server errors are worth retrying; other client
/// errors (bad key, wrong URL, no such model) are not — retrying those only
/// delays the message the user needs.
fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

/// Exponential backoff for the given zero-based attempt.
fn retry_delay(attempt: usize) -> std::time::Duration {
    let factor = 1u64 << attempt.min(4);
    std::time::Duration::from_millis((RETRY_BASE_DELAY_MS * factor).min(RETRY_MAX_DELAY_MS))
}

/// The provider's `Retry-After`, when it sent one this can act on.
///
/// The spec allows either a delay in seconds or an HTTP date; only the numeric
/// form is honoured, because a date would need the wall clock and a skewed one
/// is worse than plain backoff. `Retry-After: 0` is deliberately ignored so a
/// provider that answers instantly is not hammered in a tight loop.
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<std::time::Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let seconds: u64 = value.trim().parse().ok()?;
    if seconds == 0 {
        return None;
    }
    Some(std::time::Duration::from_secs(seconds).min(RETRY_MAX_WAIT))
}

/// Sends one chat request and returns the assembled message plus which blocks
/// were already delivered through streaming deltas.
///
/// The request is built by `build` rather than taken ready-made so it can be
/// re-issued on a retry: `RequestBuilder` cannot be cloned by this build of
/// reqwest (no `clone` feature), and rebuilding a small JSON body is cheaper
/// than widening the dependency's feature set for it.
///
/// Only the parts that can safely be repeated are repeated: a connection
/// failure, a timeout, `429`, and `5xx`. Once the response body has started
/// streaming, a failure is returned instead of retried — deltas for the
/// abandoned attempt were already forwarded to the observer, so a second
/// attempt would duplicate them in the transcript.
pub(crate) async fn send_request<F>(
    build: F,
    stream: bool,
    thinking: bool,
    observer: &mut dyn ChatObserver,
) -> Result<(ChatResponseMessage, StreamedOutput), String>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    let mut last_error = String::from("chat request failed");

    for attempt in 0..MAX_ATTEMPTS {
        let response = match build().send().await {
            Ok(response) => response,
            Err(error) => {
                last_error = format!("Failed to send chat request: {}", describe_error(&error));
                if attempt + 1 < MAX_ATTEMPTS {
                    let delay = retry_delay(attempt);
                    observer.info(&format!(
                        "{} — retrying in {}s (attempt {}/{MAX_ATTEMPTS})",
                        last_error,
                        delay.as_secs_f32().round() as u64,
                        attempt + 1
                    ));
                    tokio::time::sleep(delay).await;
                }
                continue;
            }
        };

        let status = response.status();
        if !status.is_success() {
            let wait = retry_after(response.headers());
            let body = response.text().await.unwrap_or_default();
            last_error = format!("HTTP error {}: {}", status, body);
            if is_retryable_status(status) && attempt + 1 < MAX_ATTEMPTS {
                // A provider that says how long to wait knows better than the
                // backoff schedule; that is the whole point of the header.
                let delay = wait.unwrap_or_else(|| retry_delay(attempt));
                observer.info(&format!(
                    "{} — retrying in {}s (attempt {}/{MAX_ATTEMPTS})",
                    status,
                    delay.as_secs(),
                    attempt + 1
                ));
                tokio::time::sleep(delay).await;
                continue;
            }
            return Err(last_error);
        }

        return read_response(response, stream, thinking, observer).await;
    }

    Err(last_error)
}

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