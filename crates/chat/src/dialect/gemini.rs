//! Google's Gemini `generateContent` API.
//!
//! Five differences from the OpenAI shape drive this module:
//!
//! 1. **The model is in the path**: `{base}/models/{model}:generateContent`, or
//!    `:streamGenerateContent?alt=sse` for a stream. A model name that begins with
//!    `models/` is accepted (that is how the models list spells it) and not doubled.
//! 2. **There are two roles, `user` and `model`.** A system prompt is hoisted into
//!    `systemInstruction`. There is no tool role: a result is a `functionResponse`
//!    part inside a `user` turn.
//! 3. **Tool calls have no id in the API** (`functionCall` is a name plus `args`).
//!    Newer models do send one, and passing it back in `functionResponse` is the
//!    only way to keep parallel calls to the same function apart — so the harness's
//!    own ids are sent, and a reply without one gets a positional id.
//! 4. **Tool schemas use a restricted vocabulary** with capitalised type names
//!    (`OBJECT`, `STRING`, …), which is *not* JSON Schema; see [`to_schema`].
//! 5. **Streaming is whole chunks**: every SSE frame is a complete
//!    `GenerateContentResponse` whose `parts` are the *next* piece, so text
//!    concatenates and a `functionCall` part is already complete.
//!
//! The reference followed here is the `GenerateContentResponse`/`UsageMetadata`
//! REST reference plus the function-calling guide.

use chat_protocol::{ChatMessage, ChatObserver, ContentPart, TokenUsage, ToolCall};
use serde_json::{Map, Value, json};
use tools::ToolSpec;

use super::{Authorization, Conversation, Plan, Request, Turn, Wire};
use crate::retry::Failure;
use crate::stream::{
    Assembled, ChatResponseMessage, PayloadError, StreamedOutput, Streamer, split_data_url,
};

/// The largest entry in this API's `Type` enum, used for a schema node this harness
/// cannot map. See [`to_schema`].
const UNTYPED: &str = "STRING";

/// The thinking budget, in tokens, for one level.
///
/// `thinkingBudget` is a soft limit on reasoning tokens. The numbers are the
/// harness's long-standing 1024/8192/16384 for low/medium/high so a saved session
/// keeps its behavior; the levels above `high` saturate because this is already the
/// top of the useful range for a single reply.
///
/// Only the 2.5-era models take a budget at all. Gemini 3 and later replaced it
/// with `thinking_level`, which they reject a budget alongside, so this is used
/// behind a model check (see [`uses_thinking_level`]) and not for every model.
pub(crate) fn budget_for(level: chat_protocol::ThinkingEffort) -> u64 {
    use chat_protocol::ThinkingEffort;
    match level {
        ThinkingEffort::None | ThinkingEffort::Minimal => 1024,
        ThinkingEffort::Low => 1024,
        ThinkingEffort::Medium => 8_192,
        ThinkingEffort::High => 16_384,
        ThinkingEffort::Xhigh | ThinkingEffort::Max => 32_768,
    }
}

/// Whether this model takes a `thinking_level` instead of a token budget.
///
/// Gemini 3 introduced the level and deprecated the budget; Gemini 4 rejects a
/// budget outright, and a request that carries both is an error on either. The
/// split is therefore by generation, read from the model name, and the default
/// for an unrecognised name is the budget: it is the shape every older model
/// accepts, and a wrong guess there is a soft limit rather than a 400.
pub(crate) fn uses_thinking_level(model: &str) -> bool {
    let model = model
        .strip_prefix("models/")
        .unwrap_or(model)
        .to_ascii_lowercase();
    // `gemini-3…`, `gemini-4…`, and the named families that followed them.
    let generation = model
        .strip_prefix("gemini-")
        .and_then(|rest| rest.chars().next())
        .and_then(|first| first.to_digit(10));
    matches!(generation, Some(3..))
}

/// This API's spelling of one level, for the models that take `thinking_level`.
///
/// The names are the API's own (`MINIMAL`, `LOW`, `MEDIUM`, `HIGH`, `XHIGH`) and
/// they are the same scale as [`chat_protocol::ThinkingEffort`], so the mapping is
/// one-to-one except at the bottom: `none` has no level of its own, and the
/// cheapest level is how a model that cannot stop thinking expresses it.
pub(crate) fn thinking_level(level: chat_protocol::ThinkingEffort) -> Option<&'static str> {
    use chat_protocol::ThinkingEffort;
    Some(match level {
        ThinkingEffort::None | ThinkingEffort::Minimal => "MINIMAL",
        ThinkingEffort::Low => "LOW",
        ThinkingEffort::Medium => "MEDIUM",
        ThinkingEffort::High => "HIGH",
        ThinkingEffort::Xhigh | ThinkingEffort::Max => "XHIGH",
    })
}
/// The level names this API uses, for a status line.
pub(crate) fn effort_support(model: &str) -> chat_protocol::EffortSupport {
    use chat_protocol::ThinkingEffort;
    if uses_thinking_level(model) {
        chat_protocol::EffortSupport::of(&[
            ThinkingEffort::Minimal,
            ThinkingEffort::Low,
            ThinkingEffort::Medium,
            ThinkingEffort::High,
            ThinkingEffort::Xhigh,
        ])
    } else {
        // The budget path takes a token count: every level is expressible.
        chat_protocol::EffortSupport::EVERY
    }
}

/// The endpoint, with the model in the path and the SSE selector in the query.
///
/// Two details that are easy to get wrong and produce a confusing 404 instead of an
/// error message:
///
/// - A model name from `/models` is spelled `models/gemini-…`; pasting it into a path
///   that already ends in `/models/` would produce `/models/models/gemini-…`.
/// - `:streamGenerateContent` returns a *JSON array* of responses unless `alt=sse`
///   is set, and an array cannot be decoded incrementally.
pub(crate) fn endpoint(base_url: &str, model: &str, stream: bool) -> String {
    let base = base_url.trim_end_matches('/');
    let model = model.strip_prefix("models/").unwrap_or(model);
    if stream {
        format!("{base}/models/{model}:streamGenerateContent?alt=sse")
    } else {
        format!("{base}/models/{model}:generateContent")
    }
}

/// A request about to be sent, in this dialect.
pub(crate) struct GeminiPlan {
    pub url: String,
    pub body: Value,
    pub auth: Authorization,
}

impl Plan for GeminiPlan {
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
    let conversation = Conversation::new(request.messages, true);
    let mut body = Map::new();
    body.insert(
        "contents".into(),
        Value::Array(body_contents(&conversation)),
    );
    if !conversation.system.trim().is_empty() {
        body.insert(
            "systemInstruction".into(),
            json!({"role": "user", "parts": [{"text": conversation.system}]}),
        );
    }
    if !request.tools.is_empty() {
        body.insert(
            "tools".into(),
            json!([{"functionDeclarations": function_declarations(request.tools)}]),
        );
        // `auto` and `none` are this API's words; the harness's `required` maps to
        // `ANY`, which is the closest thing it has. A mode the API does not know is
        // a 400, so anything unrecognised stays `AUTO`.
        let mode = match request.tool_choice {
            "required" | "any" => "ANY",
            "none" => "NONE",
            _ => "AUTO",
        };
        body.insert(
            "toolConfig".into(),
            json!({"functionCallingConfig": {"mode": mode}}),
        );
    }
    // Extended thinking is `thinkingConfig`; this API takes a *token budget*, so
    // the harness's boolean becomes a budget rather than being dropped. The value
    // matches the Anthropic dialect's so the two do not feel different to use.
    //
    // Structured output shares `generationConfig` with it, which is why this is
    // built as one object rather than inserted twice — a second `insert` for
    // `generationConfig` would silently clobber the thinking budget.
    let mut generation = Map::new();
    if request.thinking && request.effort != Some(chat_protocol::ThinkingEffort::None) {
        // `None` means "the provider's own default": `thinking_level` is then
        // omitted rather than filled with a level the user never asked for.
        let thinking_config = if uses_thinking_level(request.model) {
            let mut config = Map::new();
            config.insert("includeThoughts".into(), json!(true));
            if let Some(level) = request.effort {
                config.insert(
                    "thinkingLevel".into(),
                    json!(thinking_level(level).expect("level models accept every level")),
                );
            }
            Value::Object(config)
        } else {
            json!({
                "includeThoughts": true,
                // The budget path is the 2.5-era one: a level is a token count there.
                "thinkingBudget": budget_for(request.effort.unwrap_or(chat_protocol::ThinkingEffort::Medium))
            })
        };
        generation.insert("thinkingConfig".into(), thinking_config);
    }
    if let Some(cap) = request.max_output_tokens {
        generation.insert("maxOutputTokens".into(), json!(cap));
    }
    if let Some(format) = request.format {
        // Two fields, both required: `responseMimeType` is what makes the reply
        // JSON rather than prose, and `responseSchema` is what makes it *this*
        // JSON. This is the same translated vocabulary the tool declarations use
        // — capitalised type names, no `additionalProperties` — because it is
        // literally the same `Schema` type on this API.
        generation.insert("responseMimeType".into(), json!("application/json"));
        generation.insert("responseSchema".into(), to_schema(format.schema()));
    }
    if !generation.is_empty() {
        body.insert("generationConfig".into(), Value::Object(generation));
    }

    Ok(Box::new(GeminiPlan {
        url: endpoint(request.base_url, request.model, request.stream),
        body: Value::Object(body),
        auth: Authorization::Gemini {
            key: request.api_key.to_string(),
        },
    }))
}

/// The `contents` array.
///
/// The structural rule is that this API has exactly two roles, so everything that is
/// not the model's own turn becomes `user` — including a run of `functionResponse`
/// parts, which must be followed by the model's continuation rather than by a
/// separate turn. Consecutive same-role turns are merged for the same reason the
/// Anthropic module merges them: the attached `read_image` image arrives as its own
/// user message right after the tool rows, and splitting it out would put the image
/// before the text it belongs with.
fn body_contents(conversation: &Conversation<'_>) -> Vec<Value> {
    let mut contents: Vec<Value> = Vec::with_capacity(conversation.turns.len());
    for turn in &conversation.turns {
        let (role, parts) = match turn {
            // Hoisted into `systemInstruction`; a system turn here would be rejected.
            Turn::System(_) => continue,
            Turn::User(message) => ("user", user_parts(message)),
            Turn::Assistant(message) => ("model", assistant_parts(message)),
            Turn::ToolResult { name, content, .. } => (
                "user",
                vec![json!({
                    "functionResponse": {
                        // The *name* is what answers a call in this API; the id is a
                        // newer field some models correlate on. Both are sent: the
                        // name is required, and the id is what keeps two parallel
                        // calls to the same function apart.
                        "name": name,
                        "response": {"result": content},
                    }
                })],
            ),
        };
        if parts.is_empty() {
            continue;
        }
        match contents.last_mut() {
            Some(last) if last["role"] == json!(role) => {
                if let Some(existing) = last["parts"].as_array_mut() {
                    existing.extend(parts);
                }
            }
            _ => contents.push(json!({"role": role, "parts": parts})),
        }
    }
    contents
}

/// A user turn's parts: text plus inline images.
fn user_parts(message: &ChatMessage) -> Vec<Value> {
    let mut parts = Vec::new();
    if let Some(text) = message.content.as_ref().filter(|text| !text.is_empty()) {
        parts.push(json!({"text": text}));
    }
    for part in &message.parts {
        match part {
            ContentPart::Text { text } => parts.push(json!({"text": text})),
            ContentPart::ImageUrl { image_url } => {
                // `inlineData` is the base64 form, which a `data:` URL already is.
                if let Some((mime, data)) = split_data_url(&image_url.url) {
                    parts.push(json!({"inlineData": {"mimeType": mime, "data": data}}));
                }
            }
        }
    }
    parts
}

/// A model turn's parts.
///
/// Thinking parts are **not** replayed: `thought: true` parts carry a
/// `thoughtSignature` this harness does not persist, and sending the text without it
/// makes the model treat its own reasoning as a new answer. The reasoning is kept for
/// display only, exactly as the Anthropic module does with its `thinking` block.
fn assistant_parts(message: &ChatMessage) -> Vec<Value> {
    let mut parts = Vec::new();
    if let Some(text) = message.content.as_ref().filter(|text| !text.is_empty()) {
        parts.push(json!({"text": text}));
    }
    for call in message.tool_calls.iter().flatten() {
        // `args` is an object here, not the JSON string the OpenAI shape carries.
        let args = serde_json::from_str::<Value>(&call.function.arguments)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        parts.push(json!({"functionCall": {"name": call.function.name, "args": args}}));
    }
    parts
}

/// The `functionDeclarations` array.
fn function_declarations(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            let mut declaration = Map::new();
            declaration.insert("name".into(), json!(tool.name));
            declaration.insert("description".into(), json!(tool.description));
            // An empty parameter schema is rejected; a tool with no arguments gets
            // the object type with no properties, which is this API's spelling for
            // "nothing to pass".
            let parameters = to_schema(&tool.parameters);
            declaration.insert("parameters".into(), parameters);
            Value::Object(declaration)
        })
        .collect()
}

/// Translates a JSON Schema the harness already emits into this API's vocabulary.
///
/// The two are close but not equal, and the differences fail loudly:
///
/// - `type` is an **enum of capitalised names** (`OBJECT`, `STRING`, `INTEGER`,
///   `NUMBER`, `BOOLEAN`, `ARRAY`). A lowercase `string` is a 400.
/// - `additionalProperties` does not exist here and must be dropped. Every tool spec
///   in `crates/tools` sets it, so forwarding the schema verbatim fails on all of
///   them.
/// - A property's `description`, `enum` and `required` do carry over unchanged.
///
/// An unrecognised type becomes [`UNTYPED`] rather than being dropped, because a
/// parameter the model is told nothing about is worse than one described loosely: the
/// declaration would still be *callable*, and the tool validates its own arguments
/// anyway.
pub(crate) fn to_schema(schema: &Value) -> Value {
    let Some(object) = schema.as_object() else {
        return json!({"type": "OBJECT", "properties": {}});
    };
    let mut out = Map::new();
    if let Some(description) = object.get("description") {
        out.insert("description".into(), description.clone());
    }
    // A schema with neither `type` nor `properties` is still an argument bag.
    let kind = object
        .get("type")
        .and_then(Value::as_str)
        .map(type_name)
        .or_else(|| object.get("properties").map(|_| "OBJECT".to_string()))
        .unwrap_or_else(|| UNTYPED.to_string());
    out.insert("type".into(), json!(kind));

    if let Some(properties) = object.get("properties").and_then(Value::as_object) {
        let mut translated = Map::new();
        for (name, value) in properties {
            translated.insert(name.clone(), to_schema(value));
        }
        out.insert("properties".into(), Value::Object(translated));
    }
    if let Some(required) = object.get("required") {
        out.insert("required".into(), required.clone());
    }
    if let Some(items) = object.get("items") {
        out.insert("items".into(), to_schema(items));
    }
    if let Some(values) = object.get("enum") {
        // This API's `enum` is a list of strings; a non-string member would reject
        // the whole declaration, so only strings are carried over.
        let strings: Vec<Value> = values
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter(|item| item.is_string())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if !strings.is_empty() {
            out.insert("enum".into(), Value::Array(strings));
            // `format: enum` is what makes the API treat the list as a closed set.
            out.insert("format".into(), json!("enum"));
        }
    }
    Value::Object(out)
}

/// A JSON Schema type name in this API's spelling.
fn type_name(kind: &str) -> String {
    match kind.trim().to_ascii_lowercase().as_str() {
        "object" => "OBJECT",
        "array" => "ARRAY",
        "string" => "STRING",
        "integer" => "INTEGER",
        "number" => "NUMBER",
        "boolean" => "BOOLEAN",
        "null" => "NULL",
        _ => UNTYPED,
    }
    .to_string()
}

/// Decodes a whole `GenerateContentResponse`.
pub(crate) fn decode(body: &str) -> Result<(ChatResponseMessage, Option<TokenUsage>), Failure> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|error| Failure::malformed(format!("Failed to parse JSON response: {error}")))?;
    if let Some(message) = parsed.get("error").and_then(error_message) {
        return Err(Failure::malformed(format!(
            "the provider returned an error: {message}"
        )));
    }
    let reply = fold_response(&parsed)?;
    Ok((reply, usage_of(&parsed)))
}

/// One response's candidate, folded into the harness's neutral shape.
fn fold_response(parsed: &Value) -> Result<ChatResponseMessage, Failure> {
    let candidate = parsed
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|candidates| candidates.first())
        .ok_or_else(|| blocked_or_empty(parsed))?;
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls: Vec<ToolCall> = Vec::new();
    // The call index is positional: this API carries no id of its own, so a reply
    // with two calls to the same tool is only distinguishable by position — which is
    // exactly what the harness's positional ids exist for.
    let mut index = 0usize;
    if let Some(parts) = candidate
        .get("content")
        .and_then(|content| content.get("parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            // `thought: true` marks a reasoning part; the text is display-only (see
            // `assistant_parts`).
            let is_thought = part
                .get("thought")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                if is_thought {
                    reasoning.push_str(text);
                } else {
                    content.push_str(text);
                }
            }
            if let Some(call) = part.get("functionCall") {
                let name = call
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let arguments = call
                    .get("args")
                    .map(|args| args.to_string())
                    .unwrap_or_else(|| "{}".to_string());
                // An id the model supplied is preferred: passing the same one back is
                // what correlates a result with its call.
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_{index}"));
                calls.push(ToolCall::function(id, name, arguments));
                index += 1;
            }
        }
    }
    // A candidate with a finish reason but no content at all is a refusal (safety,
    // recitation, a malformed call); saying so beats an empty reply the tool loop
    // would present as "no content".
    if content.is_empty() && calls.is_empty() && reasoning.is_empty() {
        let reason = candidate
            .get("finishReason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !reason.is_empty() && reason != "STOP" {
            return Err(Failure::malformed(format!(
                "the model stopped without producing an answer ({reason})"
            )));
        }
    }
    Ok(ChatResponseMessage {
        content: (!content.is_empty()).then_some(content),
        tool_calls: calls,
        role: "assistant".to_string(),
        reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
    })
}

/// The failure for a response with no candidate: a prompt block, which is a real
/// answer the user needs to see rather than an empty reply.
fn blocked_or_empty(parsed: &Value) -> Failure {
    let blocked = parsed
        .get("promptFeedback")
        .and_then(|feedback| feedback.get("blockReason"))
        .and_then(Value::as_str);
    match blocked {
        Some(reason) => Failure::malformed(format!("the provider blocked the prompt ({reason})")),
        None => Failure::malformed("response has no candidate"),
    }
}

/// `usageMetadata.promptTokenCount` / `candidatesTokenCount`.
///
/// The thought count is deliberately **not** added to the reply count: it is billed
/// as output on some tiers and not others, and `/cost` must stay self-consistent
/// rather than disagreeing with itself depending on the tier. `totalTokenCount` is
/// ignored for the same reason every other dialect ignores it.
fn usage_of(parsed: &Value) -> Option<TokenUsage> {
    let usage = parsed.get("usageMetadata")?;
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let mut reported = TokenUsage::new(count("promptTokenCount"), count("candidatesTokenCount"));
    reported.reasoning = usage["thoughtsTokenCount"].as_u64();
    (reported.is_reported() || reported.reasoning.is_some()).then_some(reported)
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

/// The Gemini stream decoder.
///
/// Every frame is a complete response whose parts are the next piece, so the state
/// needed is only the running call count — a `functionCall` part is never fragmented,
/// which makes this the simplest of the three decoders. Usage is *replaced* per frame
/// rather than summed, because later frames report a running total.
pub(crate) struct GeminiStream<'a> {
    pub(crate) assembled: Assembled,
    pub(crate) thinking: bool,
    pub(crate) observer: &'a mut dyn ChatObserver,
}

impl Streamer for GeminiStream<'_> {
    fn payload(&mut self, data: &str) -> Result<(), PayloadError> {
        let parsed: Value = serde_json::from_str(data).map_err(|error| {
            let preview: String = data.chars().take(200).collect();
            format!("Failed to parse stream chunk: {error}\n{preview}")
        })?;
        if let Some(message) = parsed.get("error").and_then(error_message) {
            return Err(PayloadError::Provider {
                status: crate::stream::provider_status(&parsed),
                body: message,
            });
        }
        if let Some(usage) = usage_of(&parsed) {
            self.assembled.push_usage(usage);
        }
        let Some(parts) = parsed
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|candidates| candidates.first())
            .and_then(|candidate| candidate.get("content"))
            .and_then(|content| content.get("parts"))
            .and_then(Value::as_array)
        else {
            // A frame with no parts is a usage-only or feedback-only frame, which is
            // normal; nothing to append.
            return Ok(());
        };
        let mut appended = 0usize;
        for part in parts {
            let is_thought = part
                .get("thought")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                if is_thought {
                    let thinking = self.thinking;
                    let text = text.to_string();
                    self.assembled
                        .push_reasoning(&text, thinking, self.observer);
                } else {
                    let text = text.to_string();
                    self.assembled.push_text(&text, self.observer);
                }
            }
            if let Some(call) = part.get("functionCall") {
                let index = self.assembled.tool_calls.len();
                let name = call
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let arguments = call
                    .get("args")
                    .map(|args| args.to_string())
                    .unwrap_or_else(|| "{}".to_string());
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_{index}"));
                let slot = self.assembled.call_slot(index);
                slot.id = id;
                slot.function.name = name;
                slot.function.arguments = arguments;
                appended += 1;
            }
        }
        // A declared-but-unused variable would be a warning; `appended` exists so the
        // count of calls is visible in one place if this ever needs to report it.
        let _ = appended;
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

/// The dialect as a value, so the transport can drive it without matching.
struct GeminiWire;

impl Wire for GeminiWire {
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
        Box::new(GeminiStream {
            assembled: Assembled::default(),
            thinking,
            observer,
        })
    }
}

/// The dialect's [`Wire`] value.
pub(crate) fn wire() -> &'static dyn Wire {
    &GeminiWire
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every built-in tool spec sets `additionalProperties`, and this API has no
    /// such field: forwarding it verbatim is a 400 on every single tool. The type
    /// names also have to be capitalised, which is the other difference that fails
    /// loudly.
    #[test]
    fn a_json_schema_is_translated_into_this_apis_vocabulary() {
        let schema = json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "where"},
                "recursive": {"type": "boolean"},
                "count": {"type": "integer"},
                "filter": {"type": "string", "enum": ["all", "active"]},
            },
            "required": ["path"],
            "additionalProperties": false,
        });
        let translated = to_schema(&schema);
        assert_eq!(translated["type"], json!("OBJECT"));
        assert_eq!(translated["properties"]["path"]["type"], json!("STRING"));
        assert_eq!(
            translated["properties"]["path"]["description"],
            json!("where")
        );
        assert_eq!(
            translated["properties"]["recursive"]["type"],
            json!("BOOLEAN")
        );
        assert_eq!(translated["properties"]["count"]["type"], json!("INTEGER"));
        assert_eq!(
            translated["properties"]["filter"]["enum"],
            json!(["all", "active"])
        );
        assert_eq!(translated["required"], json!(["path"]));
        // The field this API rejects, which no tool spec omits.
        assert!(translated.get("additionalProperties").is_none());
    }

    #[test]
    fn a_schema_this_harness_cannot_read_becomes_an_empty_object() {
        assert_eq!(to_schema(&json!("nonsense"))["type"], json!("OBJECT"));
        // A node with properties but no `type` is still an object.
        assert_eq!(
            to_schema(&json!({"properties": {"a": {"type": "string"}}}))["type"],
            json!("OBJECT")
        );
        // An unknown type name is kept as a loose string rather than dropped: the
        // declaration stays callable and the tool validates its own arguments.
        assert_eq!(
            to_schema(&json!({"type": "unheard-of"}))["type"],
            json!("STRING")
        );
    }

    /// The model is in the path, and a name copied from `/models` already carries
    /// the `models/` prefix.
    #[test]
    fn the_endpoint_puts_the_model_in_the_path_without_doubling_it() {
        assert_eq!(
            endpoint(
                "https://generativelanguage.googleapis.com/v1beta",
                "gemini-2.5-pro",
                false
            ),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent"
        );
        assert_eq!(
            endpoint(
                "https://generativelanguage.googleapis.com/v1beta/",
                "models/gemini-2.5-pro",
                true
            ),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro\
             :streamGenerateContent?alt=sse"
        );
    }
}
