//! The Anthropic Messages API: `POST {base}/messages`, `content[]` blocks, SSE events
//! per block.
//!
//! Four differences from the OpenAI shape drive this module:
//!
//! 1. **The system prompt is a top-level field**; a `system` role in `messages` is a 400.
//! 2. **Tool results are `user` turns**, and every call in an assistant turn must be
//!    answered in *one* such turn.
//! 3. **`max_tokens` is required**, so the harness sends the largest window the endpoint
//!    documents and lets the model stop on its own.
//! 4. **Streaming is block-oriented**: a start event announces a block, deltas carry the
//!    pieces, a stop event closes it.
//!
//! The API reference this follows is `platform.claude.com/docs/en/api/messages`.

use chat_protocol::{ChatMessage, ChatObserver, ContentPart, Role, TokenUsage, ToolCall};
use serde_json::{Map, Value, json};
use tools::ToolSpec;

use super::{Authorization, Conversation, Plan, Request, Turn, Wire};
use crate::retry::Failure;
use crate::stream::{
    Assembled, ChatResponseMessage, PayloadError, StreamedOutput, Streamer, split_data_url,
};

/// The `anthropic-version` this module speaks.
///
/// Pinned deliberately: the header is required, and an unpinned value would make a
/// resumed session behave differently after a server-side deploy.
pub(crate) const API_VERSION: &str = "2023-06-01";

/// The `max_tokens` every request sends, since the API requires one. It is a
/// *ceiling on the reply*, not a target: 64k so a long `str_replace` argument is not
/// cut in half, and a model with a smaller window clamps it itself.
pub(crate) const MAX_TOKENS: u64 = 64_000;

/// Whether extended thinking is requested, and with what budget. `max_tokens` must
/// exceed the budget, so the two are coupled and the value is clamped.
pub(crate) const THINKING_BUDGET: u64 = 8_000;

/// Per-level extended-thinking budgets for models that still accept that shape.
pub(crate) fn budget_for(level: chat_protocol::ThinkingEffort) -> u64 {
    use chat_protocol::ThinkingEffort;
    match level {
        ThinkingEffort::None | ThinkingEffort::Minimal | ThinkingEffort::Low => 1_024,
        ThinkingEffort::Medium => 8_192,
        ThinkingEffort::High | ThinkingEffort::Xhigh | ThinkingEffort::Max => 16_384,
    }
}
/// This API's spelling of one effort level, for the models that take one.
///
/// `none` and `minimal` have no level of their own, so the cheapest accepted level is
/// how "almost no reasoning" is expressed.
pub(crate) fn effort_name(level: chat_protocol::ThinkingEffort) -> Option<&'static str> {
    use chat_protocol::ThinkingEffort;
    Some(match level {
        ThinkingEffort::None | ThinkingEffort::Minimal => "low",
        ThinkingEffort::Low => "low",
        ThinkingEffort::Medium => "medium",
        ThinkingEffort::High => "high",
        ThinkingEffort::Xhigh => "xhigh",
        ThinkingEffort::Max => "max",
    })
}
/// Whether this model takes `thinking: {type: "adaptive"}` plus an effort.
///
/// Claude 5 introduced the shape and rejects the legacy budget alongside it. An
/// unrecognised name keeps the budget: it is the shape every older model accepts, and
/// a wrong guess there is a soft limit rather than a 400.
pub(crate) fn uses_adaptive_thinking(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    let Some(rest) = model.strip_prefix("claude-") else {
        return false;
    };
    // `claude-opus-5`, `claude-sonnet-5-1`, `claude-mythos-1`: the generation is
    // the first number that follows the family name.
    let generation = rest
        .split(['-', '_', '.'])
        .find_map(|part| part.parse::<u32>().ok());
    matches!(generation, Some(generation) if generation >= 5)
}

/// The endpoint: `{base}/messages`. The `stream` field in the body decides streaming,
/// so the parameter is unused but stays so all three dialects answer one question.
pub(crate) fn endpoint(base_url: &str, _model: &str, _stream: bool) -> String {
    format!("{}/messages", base_url.trim_end_matches('/'))
}

/// A request about to be sent, in this dialect.
pub(crate) struct AnthropicPlan {
    pub url: String,
    pub body: Value,
    pub auth: Authorization,
}

impl Plan for AnthropicPlan {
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
    // Hoisted: this API rejects a `system` role inside `messages`.
    let conversation = Conversation::new(request.messages, true);
    let messages = body_messages(&conversation);
    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    // The API requires a ceiling. A caller that asked for a smaller one gets it; it is
    // never *raised* above MAX_TOKENS, the largest window this model family documents.
    let max_tokens = request
        .max_output_tokens
        .map(|cap| u64::from(cap).min(MAX_TOKENS))
        .unwrap_or(MAX_TOKENS);
    body.insert("max_tokens".into(), json!(max_tokens));
    body.insert("messages".into(), Value::Array(messages));
    if !conversation.system.trim().is_empty() {
        body.insert("system".into(), json!(conversation.system));
    }
    body.insert("stream".into(), json!(request.stream));
    if !request.tools.is_empty() {
        body.insert("tools".into(), Value::Array(tool_values(request.tools)));
        // `auto` and `required` are the harness's two words; this API spells them
        // `auto` and `any`, and anything else is a 400 — so it falls back to `auto`.
        let kind = match request.tool_choice {
            "required" | "any" => "any",
            _ => "auto",
        };
        body.insert("tool_choice".into(), json!({"type": kind}));
    }
    if request.thinking && request.effort != Some(chat_protocol::ThinkingEffort::None) {
        // Two shapes, and the model generation decides which:
        //
        // - Claude 5 and later take `thinking: {type: "adaptive"}` with effort in
        //   `output_config.effort`; the old budget shape is a 400 there.
        // - Earlier models take only the budget shape, and a budget at or above
        //   `max_tokens` is a 400, so the clamp is not optional.
        //
        // `disabled` is omitted rather than sent: several models reject it.
        if uses_adaptive_thinking(&request.model) {
            let mut output_config = Map::new();
            if let Some(level) = request.effort {
                output_config.insert(
                    "effort".into(),
                    json!(effort_name(level).expect("adaptive models accept every level")),
                );
            }
            body.insert("thinking".into(), json!({"type": "adaptive"}));
            if !output_config.is_empty() {
                // `format` may already own this object: merge, never replace.
                match body.get_mut("output_config").and_then(Value::as_object_mut) {
                    Some(existing) => existing.extend(output_config),
                    None => {
                        body.insert("output_config".into(), Value::Object(output_config));
                    }
                }
            }
        } else {
            body.insert(
                "thinking".into(),
                json!({
                    "type": "enabled",
                    // A budget at or above `max_tokens` is a 400, so the cap (when one
                    // was set) wins over the effort.
                    "budget_tokens": request
                        .effort
                        .map_or(THINKING_BUDGET, budget_for)
                        .min(max_tokens / 2)
                }),
            );
        }
    }
    if let Some(format) = request.format {
        // `output_config.format` — *not* `output_format`, which is the SDK helper
        // name. A schema is always required here; this API has no schema-less JSON
        // mode, which is why `ResponseFormat` always carries one.
        body.insert(
            "output_config".into(),
            json!({
                "format": {
                    "type": "json_schema",
                    "schema": json_schema_for(format.schema()),
                }
            }),
        );
    }

    Ok(Box::new(AnthropicPlan {
        url: endpoint(request.base_url, request.model, request.stream),
        body: Value::Object(body),
        auth: Authorization::Anthropic {
            key: request.api_key.to_string(),
            version: API_VERSION.to_string(),
        },
    }))
}

/// A JSON Schema prepared for this API's `output_config.format`.
///
/// The vocabulary is the same one the harness emits for OpenAI, but this API's schema
/// compiler rejects two things a hand-written schema often has, both as a `400`:
///
/// - An **object with `properties` but no `required`**. The fix is one line, and a
///   caller writing "these fields, all optional" means something `required: []` can
///   express.
/// - `additionalProperties: true`, which is refused: a schema has to say which keys
///   exist. The strict `false` is the closer one.
///
/// A non-object schema is replaced with an empty strict object so the request is
/// always valid.
pub(crate) fn json_schema_for(schema: &Value) -> Value {
    match schema {
        Value::Object(_) => {
            let mut out = schema.clone();
            harden(&mut out);
            out
        }
        _ => {
            json!({"type": "object", "properties": {}, "required": [], "additionalProperties": false})
        }
    }
}

/// Applies this API's two structural rules to every object in `value`, recursively.
fn harden(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for child in map.values_mut() {
                harden(child);
            }
            let is_object = map.get("type").and_then(Value::as_str) == Some("object")
                || map.contains_key("properties");
            if is_object {
                if map.contains_key("properties") && !map.contains_key("required") {
                    map.insert("required".to_string(), json!([]));
                }
                match map.get("additionalProperties") {
                    Some(Value::Bool(true)) | None => {
                        map.insert("additionalProperties".to_string(), json!(false));
                    }
                    _ => {}
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                harden(item);
            }
        }
        _ => {}
    }
}

/// The `messages` array: this dialect's hardest conversion. A `tool_result` belongs to
/// a **user** turn, which has two consequences:
///
/// - Consecutive tool results merge into one user message: the API would combine them
///   itself, but doing it client-side keeps the request readable and the cache key
///   stable.
/// - A user message after a tool result is merged into the same turn, because the
///   harness emits an attached `read_image` image as a separate user message right
///   after the tool rows. Left separate, the image would land before the results it
///   depends on.
fn body_messages(conversation: &Conversation<'_>) -> Vec<Value> {
    let mut messages: Vec<Value> = Vec::with_capacity(conversation.turns.len());
    for turn in &conversation.turns {
        match turn {
            Turn::System(_) => {}
            Turn::Assistant(message) => {
                let blocks = assistant_blocks(message);
                // An assistant turn with neither text nor calls is not a turn at all,
                // and this API rejects an empty `content` array.
                if !blocks.is_empty() {
                    messages.push(json!({"role": "assistant", "content": blocks}));
                }
            }
            Turn::User(message) => {
                let blocks = user_blocks(message);
                if blocks.is_empty() {
                    continue;
                }
                // Merge into a preceding user turn, which is what a text message
                // after a batch of tool results is.
                match messages.last_mut() {
                    Some(last) if last["role"] == json!("user") => {
                        if let Some(existing) = last["content"].as_array_mut() {
                            existing.extend(blocks);
                        }
                    }
                    _ => messages.push(json!({"role": "user", "content": blocks})),
                }
            }
            Turn::ToolResult { id, content, .. } => {
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    // A tool result is always a block array here, even for a plain
                    // string: `is_error` is a sibling field, and the array form is the
                    // one that accepts it alongside text.
                    "content": [{"type": "text", "text": content}],
                });
                match messages.last_mut() {
                    Some(last) if last["role"] == json!("user") => {
                        if let Some(existing) = last["content"].as_array_mut() {
                            existing.push(block);
                        }
                    }
                    _ => messages.push(json!({"role": "user", "content": [block]})),
                }
            }
        }
    }
    messages
}

/// One assistant message's blocks: text, then the calls it asked for.
///
/// Reasoning is **not** replayed: this API requires a `thinking` block back
/// byte-identical including its `signature`, which only ever exists in the streaming
/// payload, and sending the text without it is a 400. The model does not need its own
/// earlier reasoning to continue, and the tool results carry what actually happened.
fn assistant_blocks(message: &ChatMessage) -> Vec<Value> {
    let mut blocks = Vec::new();
    if let Some(text) = message.content.as_ref().filter(|text| !text.is_empty()) {
        blocks.push(json!({"type": "text", "text": text}));
    }
    for call in message.tool_calls.iter().flatten() {
        blocks.push(json!({
            "type": "tool_use",
            "id": call.id,
            "name": call.function.name,
            // The API wants an object here, not the JSON *string* the OpenAI shape
            // carries. A malformed string becomes an empty object rather than being
            // dropped: the call still has to be answered.
            "input": parse_input(&call.function.arguments),
        }));
    }
    blocks
}

/// A tool call's arguments as an object.
fn parse_input(arguments: &str) -> Value {
    match serde_json::from_str::<Value>(arguments) {
        Ok(value @ Value::Object(_)) => value,
        // The OpenAI shape allows the empty string for "no arguments"; this API has
        // no such spelling, so it becomes the empty object.
        _ => json!({}),
    }
}

/// One user message's blocks: text plus images.
fn user_blocks(message: &ChatMessage) -> Vec<Value> {
    let mut blocks = Vec::new();
    if let Some(text) = message.content.as_ref().filter(|text| !text.is_empty()) {
        blocks.push(json!({"type": "text", "text": text}));
    }
    for part in &message.parts {
        match part {
            ContentPart::Text { text } => blocks.push(json!({"type": "text", "text": text})),
            ContentPart::ImageUrl { image_url } => {
                // Already a `data:` URL, which is exactly the base64 source this API
                // wants — only the two field names differ.
                if let Some((mime, data)) = split_data_url(&image_url.url) {
                    blocks.push(json!({
                        "type": "image",
                        "source": {"type": "base64", "media_type": mime, "data": data},
                    }));
                }
            }
        }
    }
    blocks
}

/// The tool declarations, with this API's `input_schema` wrapper.
///
/// The JSON Schema vocabulary is the one the harness emits for OpenAI and this API
/// accepts it as-is, so the spec is forwarded with only the wrapper renamed.
fn tool_values(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            let mut schema = tool.parameters.clone();
            if schema.get("type").is_none() {
                schema["type"] = json!("object");
            }
            json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": schema,
            })
        })
        .collect()
}

/// Decodes a whole (non-streamed) `Message` body.
pub(crate) fn decode(body: &str) -> Result<(ChatResponseMessage, Option<TokenUsage>), Failure> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|error| Failure::malformed(format!("Failed to parse JSON response: {error}")))?;
    if let Some(message) = parsed.get("error").and_then(error_message) {
        return Err(Failure::malformed(format!(
            "the provider returned an error: {message}"
        )));
    }
    let content = parsed
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::malformed("response has no content blocks"))?;
    let reply = fold_blocks(content);
    Ok((reply, usage_of(&parsed)))
}

/// A whole reply's blocks, folded into the harness's neutral shape. `thinking` blocks
/// are read as reasoning and kept only for display.
fn fold_blocks(blocks: &[Value]) -> ChatResponseMessage {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls: Vec<ToolCall> = Vec::new();
    for block in blocks {
        match block
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "text" => content.push_str(block.get("text").and_then(Value::as_str).unwrap_or("")),
            "thinking" => {
                reasoning.push_str(block.get("thinking").and_then(Value::as_str).unwrap_or(""))
            }
            "tool_use" => {
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                // `input` is an object; the harness's tool loop parses a *string*, so
                // it is re-serialized rather than special-cased at every reader.
                let arguments = block
                    .get("input")
                    .map(|input| input.to_string())
                    .unwrap_or_else(|| "{}".to_string());
                calls.push(ToolCall::function(id, name, arguments));
            }
            // Server-side tools and citations have no equivalent here; ignoring them
            // keeps the reply readable rather than failing a turn over a block this
            // harness never asked for.
            _ => {}
        }
    }
    ChatResponseMessage {
        content: (!content.is_empty()).then_some(content),
        tool_calls: calls,
        role: Role::ASSISTANT.as_str().to_string(),
        reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
    }
}

/// `usage.input_tokens` / `usage.output_tokens`. The streamed `message_delta`
/// carries the output count and `message_start` the input, so both are read wherever
/// they appear and the last complete pair wins.
fn usage_of(parsed: &Value) -> Option<TokenUsage> {
    let usage = parsed.get("usage")?;
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let reported = TokenUsage::new(count("input_tokens"), count("output_tokens"));
    reported.is_reported().then_some(reported)
}

fn error_message(error: &Value) -> Option<String> {
    match error {
        Value::String(message) => Some(message.clone()),
        Value::Object(fields) => fields
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    }
}

/// The Anthropic stream decoder.
///
/// Block-oriented, so the state is the block index the deltas belong to rather than a
/// call index carried in every fragment. `text`/`thinking` deltas append to the reply;
/// `tool_use` arrives as a start event with its id and name, then `input_json_delta`
/// fragments that concatenate into the arguments.
pub(crate) struct AnthropicStream<'a> {
    pub(crate) assembled: Assembled,
    pub(crate) thinking: bool,
    pub(crate) observer: &'a mut dyn ChatObserver,
    /// `input_tokens` from `message_start`, kept because later events never repeat it.
    pub(crate) input_tokens: u64,
    /// Which block index each tool call came from, so a fragment knows its call.
    pub(crate) call_for_block: std::collections::HashMap<u64, usize>,
}

impl Streamer for AnthropicStream<'_> {
    fn payload(&mut self, data: &str) -> Result<(), PayloadError> {
        let parsed: Value = serde_json::from_str(data).map_err(|error| {
            let preview: String = data.chars().take(200).collect();
            format!("Failed to parse stream event: {error}\n{preview}")
        })?;
        // An error event is the provider refusing mid-stream; the API sends it as a
        // `type: "error"` payload with an `error` object inside.
        if parsed.get("type").and_then(Value::as_str) == Some("error")
            || parsed.get("error").and_then(error_message).is_some()
        {
            let message = parsed
                .get("error")
                .and_then(error_message)
                .unwrap_or_else(|| "the stream returned an error".to_string());
            return Err(PayloadError::Provider {
                status: crate::stream::provider_status(&parsed),
                body: message,
            });
        }

        let event = parsed
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match event {
            "message_start" => {
                // The prompt count is only ever here; the closing `message_delta`
                // speaks about output tokens alone, so the halves are merged.
                if let Some(usage) = parsed.get("message").and_then(usage_of) {
                    self.input_tokens = usage.input;
                    self.assembled.push_usage(usage);
                }
            }
            "content_block_start" => {
                let index = parsed.get("index").and_then(Value::as_u64).unwrap_or(0);
                if let Some(block) = parsed.get("content_block") {
                    match block
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                    {
                        "tool_use" => {
                            let call = self.assembled.tool_calls.len();
                            self.call_for_block.insert(index, call);
                            let slot = self.assembled.call_slot(call);
                            slot.id = block
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            slot.function.name = block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                        }
                        // A text block announces itself with its first piece of text
                        // already in `content_block.text`; some gateways send it empty
                        // and start with the delta, hence the filter.
                        "text" => {
                            if let Some(text) = block.get("text").and_then(Value::as_str) {
                                let text = text.to_string();
                                self.assembled.push_text(&text, self.observer);
                            }
                        }
                        "thinking" => {
                            if let Some(text) = block.get("thinking").and_then(Value::as_str) {
                                let thinking = self.thinking;
                                let text = text.to_string();
                                self.assembled
                                    .push_reasoning(&text, thinking, self.observer);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "content_block_delta" => {
                let index = parsed.get("index").and_then(Value::as_u64).unwrap_or(0);
                let Some(delta) = parsed.get("delta") else {
                    return Ok(());
                };
                match delta
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "text_delta" => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            let text = text.to_string();
                            self.assembled.push_text(&text, self.observer);
                        }
                    }
                    "thinking_delta" => {
                        if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                            let thinking = self.thinking;
                            let text = text.to_string();
                            self.assembled
                                .push_reasoning(&text, thinking, self.observer);
                        }
                    }
                    "input_json_delta" => {
                        // The arguments arrive as a fragmented JSON *string*, which is
                        // what the harness stores, so the fragments concatenate.
                        if let Some(slice) = delta.get("partial_json").and_then(Value::as_str) {
                            let call = self.call_for_block.get(&index).copied().unwrap_or(0);
                            let slot = self.assembled.call_slot(call);
                            slot.function.arguments.push_str(slice);
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                // The only place `output_tokens` is final. A reply cut off by
                // `max_tokens` is reported: silently presenting a truncated answer as
                // complete is the worse outcome.
                if let Some(usage) = parsed.get("usage") {
                    let output = usage
                        .get("output_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let reported = TokenUsage::new(self.input_tokens, output);
                    self.assembled.push_usage(reported);
                }
            }
            // `ping`, `content_block_stop`, `message_stop`: nothing to accumulate.
            // `content_block_stop` in particular does not validate a tool call's
            // arguments — the tool loop reports a parse failure like any other.
            _ => {}
        }
        Ok(())
    }

    fn started(&self) -> bool {
        self.assembled.assistant || self.assembled.saw_reasoning
    }

    fn finish(self: Box<Self>) -> (ChatResponseMessage, StreamedOutput) {
        let Self {
            mut assembled,
            observer,
            input_tokens,
            ..
        } = *self;
        // A stream that ends without a `message_delta` still cost its input tokens.
        if assembled.usage.is_none() && input_tokens > 0 {
            assembled.push_usage(TokenUsage::new(input_tokens, 0));
        }
        assembled.finish(&mut *observer)
    }
}

/// The dialect as a value, so the transport can drive it without matching.
struct AnthropicWire;

impl Wire for AnthropicWire {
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
        Box::new(AnthropicStream {
            assembled: Assembled::default(),
            thinking,
            observer,
            input_tokens: 0,
            call_for_block: std::collections::HashMap::new(),
        })
    }
}

/// The dialect's [`Wire`] value.
pub(crate) fn wire() -> &'static dyn Wire {
    &AnthropicWire
}
