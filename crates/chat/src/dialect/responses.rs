//! OpenAI's Responses API: `POST {base}/responses`, a flat `input` item list, and
//! named SSE events.
//!
//! This is a *second* OpenAI shape, not a rename of `/chat/completions`. Three
//! differences are load-bearing:
//!
//! 1. **The URL and the item list.** `input` is a list of *items* — `message`,
//!    `function_call`, `function_call_output` — rather than roles with a nested
//!    tool-call array. A tool call and its result are two sibling items, correlated
//!    by `call_id`, and they must stay in order.
//! 2. **Tools are flat.** `{"type":"function","name":…,"parameters":…}`, not
//!    `{"type":"function","function":{…}}`.
//! 3. **The reply is `output[]`**, not `choices[]`, and streaming uses named
//!    events (`response.output_text.delta`, `response.function_call_arguments.delta`,
//!    `response.output_item.done`, …) whose payload `type` is what is read here.
//!
//! It exists because a growing number of OpenAI-compatible gateways (and OpenAI
//! itself) answer `/chat/completions` with `400 chat_completions_disabled` and
//! point at `/responses`. See `Dialect::after_chat_completions_disabled`.

use chat_protocol::{ChatMessage, ChatObserver, ContentPart, TokenUsage, ToolCall};
use serde_json::{Map, Value, json};
use tools::ToolSpec;

use super::{Authorization, Conversation, Plan, Request, Turn, Wire};
use crate::retry::Failure;
use crate::stream::{
    Assembled, ChatResponseMessage, PayloadError, StreamedOutput, Streamer, split_data_url,
};

/// The endpoint: `{base}/responses`.
pub(crate) fn endpoint(base_url: &str, _model: &str, _stream: bool) -> String {
    format!("{}/responses", base_url.trim_end_matches('/'))
}

pub(crate) struct ResponsesPlan {
    pub url: String,
    pub body: Value,
    pub auth: Authorization,
}

impl Plan for ResponsesPlan {
    fn url(&self) -> &str {
        &self.url
    }

    fn body(&self) -> &Value {
        &self.body
    }

    fn auth(&self) -> Authorization {
        self.auth.clone()
    }
}

pub(crate) fn plan(request: Request<'_>) -> Result<Box<dyn Plan>, Failure> {
    // The system prompt is hoisted into `instructions`, which is this API's
    // spelling for it; a `system` role in `input` is accepted by some gateways and
    // rejected by others, so it is not sent.
    let conversation = Conversation::new(request.messages, true);
    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert("input".into(), Value::Array(input_items(&conversation)));
    body.insert("stream".into(), json!(request.stream));
    // Replaying history ourselves means the server need not keep the conversation;
    // `store: false` keeps it stateless and avoids a second copy of the transcript.
    body.insert("store".into(), json!(false));
    if !conversation.system.trim().is_empty() {
        body.insert("instructions".into(), json!(conversation.system));
    }
    if !request.tools.is_empty() {
        body.insert("tools".into(), Value::Array(tool_values(request.tools)));
        // `auto`/`required`/`none` are all this API's own words, so unlike the
        // Anthropic and Gemini modules the harness vocabulary carries over as-is.
        body.insert("tool_choice".into(), json!(request.tool_choice));
    }
    // Reasoning is a separate object here, and only `effort` is meaningful. It is
    // sent only when the session named one: a provider that implements a subset of
    // the field rejects an empty `reasoning` object.
    if request.thinking
        && let Some(effort) = request.effort
    {
        body.insert("reasoning".into(), json!({ "effort": effort }));
    }
    // Sent only when a caller asked for a ceiling (a swarm attempt). Absent
    // otherwise: providers disagree about whether this field is supported, and a
    // default here would be a behaviour change for every turn.
    if let Some(cap) = request.max_output_tokens {
        body.insert("max_output_tokens".into(), json!(cap));
    }
    if let Some(format) = request.format {
        // `text.format` — the same inner object chat-completions calls
        // `response_format.json_schema`, under a different nesting.
        body.insert(
            "text".into(),
            json!({
                "format": {
                    "type": "json_schema",
                    "name": format.name(),
                    "strict": format.is_strict(),
                    "schema": format.schema(),
                }
            }),
        );
    }

    Ok(Box::new(ResponsesPlan {
        url: endpoint(request.base_url, request.model, request.stream),
        body: Value::Object(body),
        auth: Authorization::bearer(request.api_key),
    }))
}

/// The `input` item list.
///
/// A `message` item carries its text (and any images); a tool call and its result
/// are `function_call`/`function_call_output` items correlated by `call_id`. The
/// order is the conversation's, because this API pairs the two positionally as
/// well as by id.
fn input_items(conversation: &Conversation<'_>) -> Vec<Value> {
    let mut items: Vec<Value> = Vec::with_capacity(conversation.turns.len());
    for turn in &conversation.turns {
        match turn {
            // Hoisted into `instructions`.
            Turn::System(_) => {}
            Turn::User(message) => {
                let content = user_content(message);
                if content.is_some() {
                    items.push(json!({"type": "message", "role": "user", "content": content}));
                }
            }
            Turn::Assistant(message) => {
                // Assistant text is an ordinary string here; a gateway that only
                // accepts `output_text` parts also reads the string form.
                if let Some(text) = message.content.as_ref().filter(|text| !text.is_empty()) {
                    items.push(json!({"type": "message", "role": "assistant", "content": text}));
                }
                for call in message.tool_calls.iter().flatten() {
                    items.push(json!({
                        "type": "function_call",
                        "call_id": call.id,
                        "name": call.function.name,
                        "arguments": call.function.arguments,
                    }));
                }
            }
            Turn::ToolResult { id, content, .. } => {
                items.push(json!({
                    "type": "function_call_output",
                    "call_id": id,
                    "output": content,
                }));
            }
        }
    }
    items
}

/// A user turn's `content`: a bare string when it is only text, the parts array
/// when it carries images.
fn user_content(message: &ChatMessage) -> Option<Value> {
    if message.parts.is_empty() {
        return message
            .content
            .as_ref()
            .filter(|text| !text.is_empty())
            .map(|text| json!(text));
    }
    let mut parts: Vec<Value> = Vec::with_capacity(message.parts.len() + 1);
    if let Some(text) = message.content.as_ref().filter(|text| !text.is_empty()) {
        parts.push(json!({"type": "input_text", "text": text}));
    }
    for part in &message.parts {
        match part {
            ContentPart::Text { text } => parts.push(json!({"type": "input_text", "text": text})),
            ContentPart::ImageUrl { image_url } => {
                // A `data:` URL is already the base64 form this API's
                // `input_image` takes.
                if split_data_url(&image_url.url).is_some() {
                    parts.push(json!({"type": "input_image", "image_url": image_url.url}));
                }
            }
        }
    }
    (!parts.is_empty()).then_some(Value::Array(parts))
}

/// The tool declarations, flat rather than wrapped in a `function` object.
fn tool_values(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters,
            })
        })
        .collect()
}

/// Decodes a whole (non-streamed) response body.
pub(crate) fn decode(body: &str) -> Result<(ChatResponseMessage, Option<TokenUsage>), Failure> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|error| Failure::malformed(format!("Failed to parse JSON response: {error}")))?;
    if let Some(message) = parsed.get("error").and_then(error_message) {
        return Err(Failure::malformed(format!(
            "the provider returned an error: {message}"
        )));
    }
    let reply = fold_output(&parsed)?;
    Ok((reply, usage_of(&parsed)))
}

/// Folds `output[]` (or a gateway's chat-shaped fallback) into the neutral reply.
fn fold_output(parsed: &Value) -> Result<ChatResponseMessage, Failure> {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls: Vec<ToolCall> = Vec::new();

    if let Some(items) = parsed.get("output").and_then(Value::as_array) {
        for item in items {
            match item.get("type").and_then(Value::as_str).unwrap_or_default() {
                "message" => {
                    for piece in item
                        .get("content")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if let Some(text) = piece.get("text").and_then(Value::as_str) {
                            content.push_str(text);
                        }
                    }
                }
                "function_call" => {
                    let id = item
                        .get("call_id")
                        .and_then(Value::as_str)
                        .or_else(|| item.get("id").and_then(Value::as_str))
                        .filter(|id| !id.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("call_{}", calls.len()));
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let arguments = item
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("{}")
                        .to_string();
                    calls.push(ToolCall::function(id, name, arguments));
                }
                "reasoning" => {
                    if let Some(summary) = item.get("summary").and_then(Value::as_array) {
                        for piece in summary {
                            if let Some(text) = piece.get("text").and_then(Value::as_str) {
                                reasoning.push_str(text);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // A gateway may answer with the aggregate or the chat shape; accept both so a
    // partial implementation still works.
    if content.is_empty() {
        if let Some(text) = parsed.get("output_text").and_then(flatten_text) {
            content.push_str(&text);
        } else if let Some(text) = parsed
            .get("choices")
            .and_then(|choices| choices.get(0))
            .and_then(|choice| choice.get("message"))
            .and_then(|message| message.get("content"))
            .and_then(Value::as_str)
        {
            content.push_str(text);
        }
    }

    if content.is_empty() && calls.is_empty() && reasoning.is_empty() {
        return Err(Failure::malformed(
            "the response contained no output; the provider returned an empty reply",
        ));
    }

    Ok(ChatResponseMessage {
        content: (!content.is_empty()).then_some(content),
        tool_calls: calls,
        role: "assistant".to_string(),
        reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
    })
}

/// Text from `output_text`, which providers send as a string or an array of parts.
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

/// `usage.input_tokens` / `usage.output_tokens`.
fn usage_of(parsed: &Value) -> Option<TokenUsage> {
    let usage = parsed.get("usage")?;
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let mut reported = TokenUsage::new(count("input_tokens"), count("output_tokens"));
    reported.reasoning = usage["output_tokens_details"]["reasoning_tokens"].as_u64();
    (reported.is_reported() || reported.reasoning.is_some()).then_some(reported)
}

fn error_message(error: &Value) -> Option<String> {
    match error {
        Value::String(message) => Some(message.clone()),
        Value::Object(fields) => fields
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                fields
                    .get("code")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }),
        _ => None,
    }
}

/// The Responses stream decoder.
///
/// Events are named (`response.output_text.delta`, …), but the name is ignored by
/// the shared framing: every payload carries its own `type`, so this switches on
/// that and a gateway that omits `event:` lines still decodes.
///
/// A tool call is announced by `response.output_item.added` (which carries its
/// `call_id` and `name`), streamed as `response.function_call_arguments.delta`
/// fragments keyed by `item_id`, and closed by `response.output_item.done` (which
/// carries the complete `arguments`). The last of those is authoritative: a gateway
/// that sends no deltas at all still produces a usable call.
pub(crate) struct ResponsesStream<'a> {
    pub(crate) assembled: Assembled,
    pub(crate) thinking: bool,
    pub(crate) observer: &'a mut dyn ChatObserver,
    /// `item_id` → index in `assembled.tool_calls`.
    pub(crate) call_for_item: std::collections::HashMap<String, usize>,
}

impl Streamer for ResponsesStream<'_> {
    fn payload(&mut self, data: &str) -> Result<(), PayloadError> {
        let parsed: Value = serde_json::from_str(data).map_err(|error| {
            let preview: String = data.chars().take(200).collect();
            format!("Failed to parse stream event: {error}\n{preview}")
        })?;
        let event = parsed
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();

        // Three shapes carry an error: a bare `error` payload, `response.failed`
        // with a nested error, and an `error` object on any payload.
        if event == "error" || event == "response.failed" {
            let message = parsed
                .get("error")
                .and_then(error_message)
                .or_else(|| {
                    parsed
                        .get("response")
                        .and_then(|response| response.get("error"))
                        .and_then(error_message)
                })
                .unwrap_or_else(|| "the stream returned an error".to_string());
            return Err(PayloadError::Provider {
                status: crate::stream::provider_status(&parsed),
                body: message,
            });
        }

        match event {
            "response.output_text.delta" => {
                if let Some(delta) = parsed.get("delta").and_then(Value::as_str) {
                    let delta = delta.to_string();
                    self.assembled.push_text(&delta, self.observer);
                }
            }
            // Newer models stream reasoning as summary deltas; both spellings are
            // read so a provider that uses either still reports it.
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(delta) = parsed.get("delta").and_then(Value::as_str) {
                    let thinking = self.thinking;
                    let delta = delta.to_string();
                    self.assembled
                        .push_reasoning(&delta, thinking, self.observer);
                }
            }
            "response.output_item.added" => {
                if let Some(item) = parsed.get("item") {
                    self.start_item(item);
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(slice) = parsed.get("delta").and_then(Value::as_str) {
                    let call = parsed
                        .get("item_id")
                        .and_then(Value::as_str)
                        .and_then(|id| self.call_for_item.get(id).copied())
                        .unwrap_or(0);
                    let slot = self.assembled.call_slot(call);
                    slot.function.arguments.push_str(slice);
                }
            }
            "response.output_item.done" => {
                if let Some(item) = parsed.get("item") {
                    // The done item carries the complete call, so it wins over
                    // anything the deltas accumulated.
                    if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        let call = self.start_item(item);
                        if let Some(arguments) = item.get("arguments").and_then(Value::as_str) {
                            self.assembled.call_slot(call).function.arguments =
                                arguments.to_string();
                        }
                    }
                }
            }
            "response.completed" => {
                if let Some(usage) = parsed.get("response").and_then(usage_of).map(|usage| usage) {
                    self.assembled.push_usage(usage);
                }
            }
            // `response.created`, `response.in_progress`,
            // `response.content_part.*`, `response.output_text.done`,
            // `response.function_call_arguments.done`: nothing to accumulate.
            _ => {}
        }
        Ok(())
    }

    fn started(&self) -> bool {
        self.assembled.assistant || self.assembled.saw_reasoning
    }

    fn finish(self: Box<Self>) -> (ChatResponseMessage, StreamedOutput) {
        let Self {
            assembled,
            observer,
            ..
        } = *self;
        assembled.finish(&mut *observer)
    }
}

impl ResponsesStream<'_> {
    /// Registers (or updates) a `function_call` item, returning its call index.
    fn start_item(&mut self, item: &Value) -> usize {
        let id_key = item
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| item.get("call_id").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string();
        let index = match self.call_for_item.get(&id_key) {
            Some(index) => *index,
            None => {
                let index = self.assembled.tool_calls.len();
                if !id_key.is_empty() {
                    self.call_for_item.insert(id_key, index);
                }
                index
            }
        };
        let call_id = item
            .get("call_id")
            .and_then(Value::as_str)
            .or_else(|| item.get("id").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string();
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let slot = self.assembled.call_slot(index);
        if !call_id.is_empty() {
            slot.id = call_id;
        }
        if !name.is_empty() {
            slot.function.name = name;
        }
        index
    }
}

/// The dialect as a value, so the transport can drive it without matching.
struct ResponsesWire;

impl Wire for ResponsesWire {
    fn plan(&self, request: Request<'_>) -> Result<Box<dyn Plan>, Failure> {
        plan(request)
    }

    fn decode(&self, body: &str) -> Result<(ChatResponseMessage, Option<TokenUsage>), Failure> {
        decode(body)
    }

    fn streamer<'a>(
        &self,
        thinking: bool,
        observer: &'a mut dyn ChatObserver,
    ) -> Box<dyn Streamer + 'a> {
        Box::new(ResponsesStream {
            assembled: Assembled::default(),
            thinking,
            observer,
            call_for_item: std::collections::HashMap::new(),
        })
    }
}

/// The dialect's [`Wire`] value.
pub(crate) fn wire() -> &'static dyn Wire {
    &ResponsesWire
}
