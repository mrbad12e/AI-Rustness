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

/// Sends one chat request and returns the assembled message plus which blocks
/// were already delivered through streaming deltas.
pub(crate) async fn send_request(
    chat_req: reqwest::RequestBuilder,
    stream: bool,
    thinking: bool,
    observer: &mut dyn ChatObserver,
) -> Result<(ChatResponseMessage, StreamedOutput), String> {
    let mut response = chat_req
        .send()
        .await
        .map_err(|error| format!("Failed to send chat request: {}", describe_error(&error)))?;

    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!("HTTP error {}: {}", status, body));
    }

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