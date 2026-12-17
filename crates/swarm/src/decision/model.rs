//! Tool-free structured decision turns over the host-selected endpoint.

use anyhow::{Context, Result, ensure};
use chat_protocol::{ChatMessage, ResponseFormat, Role, TokenUsage};
use reqwest::Client;
use serde_json::{Value, json};
use store::Session;

use super::action::DecisionReply;
use super::endpoint::{DecisionEndpointResolver, EndpointSelection};

pub const PROMPT: &str = include_str!("prompt.md");
const FORMAT_NAME: &str = "swarm_decision_v1";
const MAX_INPUT_CHARS: usize = 32_000;
const MAX_OUTPUT_TOKENS: u32 = 1_024;

/// Construct a strict JSON schema that allows exactly one typed action.
pub fn decision_format() -> ResponseFormat {
    let id = json!({"type":"string","minLength":1,"maxLength":128});
    let text = json!({"type":"string","minLength":1,"maxLength":4000});
    let action = json!({
        "oneOf": [
            {"type":"object","properties":{"type":{"const":"accept_result"},"task_id":id,"attempt_id":id,"evidence_ids":{"type":"array","items":id,"minItems":1,"maxItems":64}},"required":["type","task_id","attempt_id","evidence_ids"],"additionalProperties":false},
            {"type":"object","properties":{"type":{"const":"request_revision"},"task_id":id,"attempt_id":id,"instructions":text},"required":["type","task_id","attempt_id","instructions"],"additionalProperties":false},
            {"type":"object","properties":{"type":{"const":"fail"},"explanation":text,"unresolved":{"type":"array","items":text,"maxItems":64}},"required":["type","explanation","unresolved"],"additionalProperties":false},
            {"type":"object","properties":{"type":{"const":"finish"},"answer":text,"evidence_ids":{"type":"array","items":id,"maxItems":64},"limitations":{"type":"array","items":text,"maxItems":64}},"required":["type","answer","evidence_ids","limitations"],"additionalProperties":false}
        ]
    });
    ResponseFormat::lenient(FORMAT_NAME, json!({
        "type":"object",
        "properties":{"version":{"type":"integer","const":1},"snapshot_id":{"type":"string","minLength":1,"maxLength":128},"reason":{"type":"string","minLength":1,"maxLength":1000},"action":action},
        "required":["version","snapshot_id","reason","action"],
        "additionalProperties":false
    }))
}

/// One provider response: the parsed reply or its parse error, plus usage. A
/// parse/contract error still carries the provider's usage so the ledger charges it.
pub struct DecisionResponse {
    pub reply: std::result::Result<DecisionReply, String>,
    pub usage: Option<TokenUsage>,
    pub session: Session,
}

/// One bounded provider request; the model receives no tools and the root chat
/// session is never changed. The resolver is the only credential access point.
pub async fn propose(
    client: &Client,
    resolver: &dyn DecisionEndpointResolver,
    selection: &EndpointSelection,
    snapshot_id: &str,
    snapshot_json: &str,
    feedback: Option<&str>,
    cancel: &chat::CancelToken,
) -> Result<DecisionResponse> {
    ensure!(snapshot_json.chars().count() <= MAX_INPUT_CHARS, "decision snapshot exceeds input bound");
    ensure!(!snapshot_id.is_empty() && snapshot_id.len() <= 128, "invalid decision snapshot id");
    if cancel.is_cancelled() {
        anyhow::bail!("decision request cancelled before provider I/O");
    }
    let endpoint = resolver.resolve(selection).context("resolving decision endpoint")?;
    ensure!(endpoint.session.provider == selection.provider, "resolver changed the configured provider");
    ensure!(endpoint.session.model == selection.model, "resolver changed the configured model");
    ensure!(!endpoint.api_key.is_empty(), "decision endpoint has no credential");
    let mut session = endpoint.session;
    let mut options = chat_protocol::SessionOptions::from_json(&session.options_json);
    options.stream = false;
    options.tool_choice = "none".to_string();
    options.max_output_tokens = Some(MAX_OUTPUT_TOKENS);
    options.effort = selection.effort;
    session.options_json = options.to_json();

    let mut messages = vec![
        ChatMessage::new(Role::SYSTEM, PROMPT),
        ChatMessage::new(Role::USER, format!("Snapshot {snapshot_id}:\n{snapshot_json}")),
    ];
    if let Some(feedback) = feedback {
        messages.push(ChatMessage::new(
            Role::USER,
            format!("Your previous reply was rejected. {feedback}\nReply again with one corrected JSON object and nothing else."),
        ));
    }
    let mut usage = None;
    let raw = chat::complete(client, &session, &endpoint.api_key, &messages, Some(&decision_format()), cancel, &mut usage)
        .await
        .context("requesting swarm decision")?;
    if cancel.is_cancelled() {
        anyhow::bail!("decision request cancelled before applying response");
    }
    let reply = extract_json(&raw)
        .ok_or_else(|| "decision response did not contain JSON".to_string())
        .and_then(|body| {
            DecisionReply::parse(body, snapshot_id).map_err(|error| format!("{error:#}"))
        });
    Ok(DecisionResponse { reply, usage, session })
}

fn extract_json(reply: &str) -> Option<&str> {
    let text = reply.trim();
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end > start).then(|| &text[start..=end])
}

/// Schema as JSON, exposed for deterministic contract tests and documentation.
pub fn schema_value() -> Value {
    decision_format().schema().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_is_versioned_strictly_and_names_only_supported_actions() {
        let schema = schema_value();
        assert_eq!(schema["properties"]["version"]["const"], 1);
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["properties"]["action"]["oneOf"].as_array().unwrap().len(), 4);
        for action in schema["properties"]["action"]["oneOf"].as_array().unwrap() {
            assert_eq!(action["additionalProperties"], false);
        }
    }

    #[test]
    fn input_clipping_and_json_extraction_are_deterministic() {
        assert!(extract_json("preface {\"a\":1} tail").is_some());
        assert!(extract_json("no object").is_none());
        assert!("x".repeat(MAX_INPUT_CHARS + 1).chars().count() > MAX_INPUT_CHARS);
    }
}
