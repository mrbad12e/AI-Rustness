//! One-shot, tool-less completion against the OpenAI-compatible Responses API.
//!
//! Compaction talks to `POST {base_url}/responses` instead of
//! `chat/completions`:
//!
//! ```text
//! POST https://{workspace}.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/responses
//! {"model": "qwen4-max", "input": "...", "max_output_tokens": 1024}
//! ```
//!
//! The whole summarization prompt travels as one `input` string and the reply
//! is capped by `max_output_tokens`, so a request can never grow past the
//! budget it is trying to free.

use anyhow::{anyhow, Result};
use context::SUMMARY_MAX_OUTPUT_TOKENS;
use reqwest::Client;
use serde::Serialize;
use serde_json::Value;
use store::Session;

/// Body of a Responses API request. Only the three fields the endpoint needs
/// are sent: the model, the single `input` string, and the output cap.
#[derive(Serialize)]
pub(crate) struct ResponsesRequest<'a> {
    pub(crate) model: &'a str,
    pub(crate) input: &'a str,
    pub(crate) max_output_tokens: usize,
}

/// Sends one Responses API request and returns the assistant text.
pub async fn complete_responses(
    client: &Client,
    session: &Session,
    api_key: &str,
    input: &str,
) -> Result<String> {
    let url = format!("{}/responses", session.base_url.trim_end_matches('/'));
    let payload = ResponsesRequest {
        model: &session.model,
        input,
        max_output_tokens: SUMMARY_MAX_OUTPUT_TOKENS,
    };

    let mut request = client.post(&url).json(&payload);
    if !api_key.is_empty() {
        request = request.bearer_auth(api_key);
    }

    let response = request
        .send()
        .await
        .map_err(|error| anyhow!("Failed to send responses request: {}", error))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| anyhow!("Failed to read responses body: {}", error))?;
    if !status.is_success() {
        return Err(anyhow!("HTTP error {}: {}", status, body));
    }

    extract_text(&body)
}

/// Pulls the assistant text out of a Responses API body.
///
/// Text normally lives in `output[].content[].text` for `output_text` parts, but
/// gateways also send a top-level `output_text` aggregate or fall back to the
/// chat-completions shape, so all three are accepted.
pub(crate) fn extract_text(body: &str) -> Result<String> {
    let parsed: Value = serde_json::from_str(body).map_err(|error| {
        anyhow!(
            "Failed to parse responses JSON: {}\nRaw body: {}",
            error,
            body
        )
    })?;

    if let Some(message) = parsed.get("error").and_then(error_message) {
        return Err(anyhow!("responses request failed: {}", message));
    }

    let text = output_items_text(&parsed)
        .or_else(|| parsed.get("output_text").and_then(flatten_text))
        .or_else(|| chat_completions_text(&parsed))
        .unwrap_or_default();
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err(anyhow!(
            "the model returned an empty response\nRaw body: {}",
            body
        ));
    }
    Ok(text)
}

/// Concatenates every `output_text`/`text` part of the `output` array.
fn output_items_text(parsed: &Value) -> Option<String> {
    let items = parsed.get("output")?.as_array()?;
    let mut text = String::new();
    for item in items {
        let Some(contents) = item.get("content").and_then(Value::as_array) else {
            continue;
        };
        for content in contents {
            let kind = content.get("type").and_then(Value::as_str).unwrap_or("");
            if !matches!(kind, "output_text" | "text" | "") {
                continue;
            }
            if let Some(piece) = content.get("text").and_then(Value::as_str) {
                text.push_str(piece);
            } else if let Some(piece) = content.get("text").and_then(flatten_text) {
                text.push_str(&piece);
            }
        }
    }
    (!text.trim().is_empty()).then_some(text)
}

/// Text from `output_text`, which providers send as a string or as an array of
/// strings/parts.
fn flatten_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => {
            let mut text = String::new();
            for part in parts {
                if let Some(piece) = part.as_str() {
                    text.push_str(piece);
                } else if let Some(piece) = part.get("text").and_then(Value::as_str) {
                    text.push_str(piece);
                }
            }
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

/// Fallback for providers that answer with the chat-completions shape.
fn chat_completions_text(parsed: &Value) -> Option<String> {
    parsed
        .get("choices")?
        .get(0)?
        .get("message")?
        .get("content")?
        .as_str()
        .map(str::to_string)
}

fn error_message(error: &Value) -> Option<String> {
    match error {
        Value::String(message) => Some(message.clone()),
        Value::Object(fields) => fields
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| fields.get("code").and_then(Value::as_str).map(str::to_string)),
        _ => None,
    }
}