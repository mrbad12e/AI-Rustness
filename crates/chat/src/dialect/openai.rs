//! The OpenAI-compatible wire format: `/chat/completions`, `choices[]`,
//! fragment-keyed tool calls.
//!
//! This is the dialect the harness spoke before [`crate::Dialect`] existed, so it is
//! the reference implementation: the other two normalize *into* the shapes this
//! module produces.

mod reasoning;
pub(crate) use reasoning::{adapter_name, effort_support};

use chat_protocol::{ChatMessage, ChatObserver, ContentPart, TokenUsage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tools::ToolSpec;

use super::{Authorization, Plan, Request, Wire};
use crate::retry::Failure;
use crate::stream::{Assembled, ChatResponseMessage, PayloadError, StreamedOutput, Streamer};

/// One entry of the `tools` array.
#[derive(Serialize, Clone)]
pub(crate) struct ApiTool {
    pub r#type: String,
    pub function: ToolSpec,
}

#[derive(Serialize)]
pub(crate) struct ChatRequest {
    pub model: String,
    /// Pre-serialized so each message keeps its own wire shape: a text-only one is
    /// the historical object and an image-bearing one is the parts array.
    pub messages: Vec<Value>,
    pub stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ApiTool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<Value>,
    /// The caller's output ceiling, when it set one. Absent otherwise, so an
    /// ordinary turn keeps the provider's own default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
}

#[derive(Deserialize, Debug)]
pub(crate) struct OpenAiResponseMessage {
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<chat_protocol::ToolCall>,
    #[allow(dead_code)]
    pub refusal: Option<String>,
    pub role: String,
    pub reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Value,
}

#[derive(Deserialize)]
pub(crate) struct ChatChoice {
    pub message: OpenAiResponseMessage,
}

#[derive(Deserialize)]
pub(crate) struct ChatResponse {
    pub choices: Vec<ChatChoice>,
    #[serde(default)]
    pub usage: Option<UsageBody>,
}

/// The provider's `usage` object, in the OpenAI-compatible shape.
///
/// Reasoning counts are diagnostic only. `total_tokens` is
/// deliberately ignored: providers disagree about whether it includes
/// reasoning or cached tokens, and summing the two parts keeps `/cost`'s own
/// arithmetic self-consistent.
#[derive(Deserialize, Debug, Clone, Copy)]
pub(crate) struct UsageBody {
    #[serde(default)]
    pub prompt_tokens: Option<u64>,
    #[serde(default)]
    pub completion_tokens: Option<u64>,
    completion_tokens_details: Option<CompletionDetails>,
    reasoning_tokens: Option<u64>,
}

#[derive(Deserialize, Debug, Clone, Copy)]
struct CompletionDetails {
    reasoning_tokens: Option<u64>,
}

impl UsageBody {
    pub(crate) fn to_usage(&self) -> TokenUsage {
        TokenUsage {
            input: self.prompt_tokens.unwrap_or(0),
            output: self.completion_tokens.unwrap_or(0),
            reasoning: self
                .completion_tokens_details
                .and_then(|details| details.reasoning_tokens)
                .or(self.reasoning_tokens),
        }
    }
}

/// One `data:` payload from an OpenAI-compatible SSE stream.
#[derive(Deserialize)]
pub(crate) struct StreamChunk {
    #[serde(default)]
    pub choices: Vec<StreamChoice>,
    #[serde(default)]
    pub error: Option<Value>,
    /// Streaming providers send the counts in a final chunk (usually one with an
    /// empty `choices` array), so the field is read on every chunk and kept when
    /// present. A stream that never sends one simply reports no usage.
    #[serde(default)]
    pub usage: Option<UsageBody>,
}

#[derive(Deserialize)]
pub(crate) struct StreamChoice {
    #[serde(default)]
    pub delta: StreamDelta,
}

#[derive(Deserialize, Default)]
pub(crate) struct StreamDelta {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Value,
    #[serde(default)]
    pub tool_calls: Vec<StreamToolCall>,
}

/// Tool calls stream in fragments keyed by `index`; ids, names, and arguments
/// each arrive in one or more deltas.
#[derive(Deserialize, Default)]
pub(crate) struct StreamToolCall {
    #[serde(default)]
    pub index: usize,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default, rename = "type")]
    pub type_field: Option<String>,
    #[serde(default)]
    pub function: Option<StreamFunction>,
}

#[derive(Deserialize, Default)]
pub(crate) struct StreamFunction {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arguments: Option<String>,
}

/// A request about to be sent, in this dialect.
pub(crate) struct OpenAiPlan {
    pub url: String,
    pub body: Value,
    pub auth: Authorization,
}

impl Plan for OpenAiPlan {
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

/// The endpoint. The OpenAI shape asks for a stream with `"stream": true` in the
/// body, so the path is the same either way; the branch exists so all three
/// dialects answer "where does this request go" in one place.
pub(crate) fn endpoint(base_url: &str, _model: &str, _stream: bool) -> String {
    format!("{}/chat/completions", base_url.trim_end_matches('/'))
}

pub(crate) fn plan(request: Request<'_>) -> Result<Box<dyn Plan>, Failure> {
    // The tool array is built from the caller's specs; the shape is
    // `{"type":"function","function":{...}}`, which is what every
    // OpenAI-compatible provider expects for native tool calling.
    let tools: Vec<ApiTool> = request
        .tools
        .iter()
        .map(|spec| ApiTool {
            r#type: "function".to_string(),
            function: spec.clone(),
        })
        .collect();
    // The messages are rebuilt as values rather than handed to `serde_json::to_value`
    // on the struct, for one reason: a message carrying images must become the
    // *parts array* this dialect expects (`text` and `image_url` parts), while a
    // text-only message must stay byte-identical to the old derive — that shape is
    // what every existing provider accepts and what the request cache keys on. The
    // text-only path therefore goes through `ChatMessage`'s own `Serialize`.
    let messages: Vec<Value> = request
        .messages
        .iter()
        .map(openai_message)
        .collect::<Result<_, _>>()?;
    let mut body = serde_json::to_value(ChatRequest {
        model: request.model.to_string(),
        messages,
        stream: request.stream,
        tools: (!tools.is_empty()).then_some(tools),
        tool_choice: Some(request.tool_choice.to_string()),
        response_format: request.format.map(|format| {
            // The one spelling this dialect has. `name` is required — a missing one
            // is a 400 rather than a default — and `strict: true` is what turns
            // "please answer in JSON" into a guarantee.
            json!({
                "type": "json_schema",
                "json_schema": {
                    "name": format.name(),
                    "strict": format.is_strict(),
                    "schema": format.schema(),
                }
            })
        }),
        max_tokens: request.max_output_tokens,
    })
    .map_err(|error| Failure::malformed(format!("could not build the request body: {error}")))?;

    reasoning::apply(&mut body, &request);
    Ok(Box::new(OpenAiPlan {
        url: endpoint(request.base_url, request.model, request.stream),
        body,
        auth: Authorization::bearer(request.api_key),
    }))
}

/// One message as this dialect spells it.
///
/// A text-only message is `{"role":…, "content":"…", "tool_calls":[…]}` exactly as
/// the derived impl produced it, because a provider that only reads that shape must
/// keep working and the request cache keys on the bytes. A message with images
/// becomes the parts array, which is the only form that carries them.
fn openai_message(message: &ChatMessage) -> Result<Value, Failure> {
    if message.parts.is_empty() {
        return serde_json::to_value(message).map_err(|error| {
            Failure::malformed(format!("could not serialize a message: {error}"))
        });
    }
    let mut parts: Vec<Value> = Vec::with_capacity(message.parts.len() + 1);
    if let Some(text) = message.content.as_ref().filter(|text| !text.is_empty()) {
        parts.push(text_part(text));
    }
    for part in &message.parts {
        match part {
            ContentPart::Text { text } => parts.push(text_part(text)),
            ContentPart::ImageUrl { image_url } => parts.push(image_part(&image_url.url)),
        }
    }
    let mut value = json!({"role": message.role.as_str(), "content": parts});
    // A tool call on an image-bearing message would be unusual, but dropping it
    // would corrupt the turn structure the API validates, so it is carried over.
    if let Some(calls) = &message.tool_calls {
        value["tool_calls"] = serde_json::to_value(calls).unwrap_or(Value::Null);
    }
    if let Some(id) = &message.tool_call_id {
        value["tool_call_id"] = json!(id);
    }
    Ok(value)
}

// New vLLM uses `reasoning`. Prefer nonempty legacy text when both are
// present; unrelated structured reasoning metadata is not display text.
fn reasoning_text(legacy: Option<String>, reasoning: Value) -> Option<String> {
    match reasoning {
        Value::String(text) => legacy.filter(|s| !s.is_empty()).or(Some(text)),
        _ => legacy,
    }
}

pub(crate) fn decode(body: &str) -> Result<(ChatResponseMessage, Option<TokenUsage>), Failure> {
    let parsed: ChatResponse = serde_json::from_str(body)
        .map_err(|error| Failure::malformed(format!("Failed to parse JSON response: {error}")))?;
    let message = parsed
        .choices
        .into_iter()
        .next()
        .map(|choice| choice.message)
        .ok_or_else(|| Failure::malformed("response has no choice"))?;
    Ok((
        ChatResponseMessage {
            content: message.content,
            tool_calls: message.tool_calls,
            role: message.role,
            reasoning_content: reasoning_text(message.reasoning_content, message.reasoning),
        },
        parsed.usage.map(|usage| usage.to_usage()),
    ))
}

/// The OpenAI stream decoder.
pub(crate) struct OpenAiStream<'a> {
    pub(crate) assembled: Assembled,
    pub(crate) thinking: bool,
    pub(crate) observer: &'a mut dyn ChatObserver,
}

impl Streamer for OpenAiStream<'_> {
    fn payload(&mut self, data: &str) -> Result<(), PayloadError> {
        let chunk: StreamChunk = serde_json::from_str(data).map_err(|error| {
            let preview: String = data.chars().take(200).collect();
            format!("Failed to parse stream chunk: {error}\n{preview}")
        })?;
        if let Some(error) = chunk.error {
            // An error chunk before any delta may carry a `5xx`/`429` code; it is
            // reported as the provider event it is so the retry policy can act on it.
            return Err(PayloadError::Provider {
                status: crate::stream::provider_status(&error),
                body: crate::stream::format_value(&error),
            });
        }

        if let Some(reported) = chunk.usage.map(|usage| usage.to_usage()) {
            self.assembled.push_usage(reported);
        }

        for choice in chunk.choices {
            let delta = choice.delta;
            if let Some(reasoning) = reasoning_text(delta.reasoning_content, delta.reasoning) {
                let thinking = self.thinking;
                self.assembled
                    .push_reasoning(&reasoning, thinking, self.observer);
            }
            if let Some(content) = delta.content {
                self.assembled.push_text(&content, self.observer);
            }
            for call in delta.tool_calls {
                extend_tool_call(&mut self.assembled, call);
            }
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

/// Folds one streamed fragment into the call at its index: ids, names and
/// arguments each arrive in one or more deltas.
fn extend_tool_call(assembled: &mut Assembled, call: StreamToolCall) {
    let entry = assembled.call_slot(call.index);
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

/// The wire value for one image part: `{"type":"image_url","image_url":{"url":…}}`.
///
/// Used by `openai_message` and kept public to the module for that reason; the
/// `pub(crate)` marker exists because `dialect/mod.rs` re-exports the pattern for a
/// future dialect that also takes OpenAI's `image_url` spelling.
pub(crate) fn image_part(url: &str) -> Value {
    json!({"type": "image_url", "image_url": {"url": url}})
}

/// A text part, for the same message body.
pub(crate) fn text_part(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

/// The dialect as a value, so the turn loop can build a request and decode the
/// reply without matching on the enum itself.
struct OpenAiWire;

impl Wire for OpenAiWire {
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
        Box::new(OpenAiStream {
            assembled: Assembled::default(),
            thinking,
            observer,
        })
    }
}

/// The dialect's [`Wire`] value.
pub(crate) fn wire() -> &'static dyn Wire {
    &OpenAiWire
}
