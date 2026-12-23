//! One provider's wire format, as a value the transport can drive.
//!
//! The three providers differ in where a request goes and how it is authorized, in
//! how a conversation is spelled, and in how a reply streams. [`Wire`] is the seam:
//! the retry loop, the silence bounds, the cancellation and the tool loop are
//! shared, and a dialect supplies only a [`Plan`] and a decoder.
//!
//! The seam is a trait object rather than a match at each site, because a `match`
//! is where a fourth dialect gets half-added, and the streaming decoder has to be a
//! trait object anyway (its lifetime borrows the observer).

use chat_protocol::{ChatMessage, ChatObserver, Dialect, ResponseFormat, TokenUsage};
use serde_json::Value;
use tools::ToolSpec;

use crate::retry::Failure;
use crate::stream::{ChatResponseMessage, Streamer};

pub(crate) mod anthropic;
pub(crate) mod gemini;
pub(crate) mod openai;
pub(crate) mod responses;

/// Everything one model request needs, in dialect-neutral terms. A struct because
/// three call sites with nine `&str`s is how an argument gets swapped unnoticed.
pub(crate) struct Request<'a> {
    pub model: &'a str,
    /// The provider's base URL, already trimmed of its trailing slash.
    pub base_url: &'a str,
    /// The whole conversation, including the system prompt.
    pub messages: &'a [ChatMessage],
    pub stream: bool,
    pub thinking: bool,
    pub effort: Option<chat_protocol::ThinkingEffort>,
    pub reasoning_adapter: Option<chat_protocol::ReasoningAdapter>,
    /// The tool specs, already filtered to the ones this turn may use.
    pub tools: &'a [ToolSpec],
    /// `auto` or `required` — the harness's own vocabulary, translated per dialect.
    pub tool_choice: &'a str,
    /// The schema a machine-readable reply must have, or `None` for prose.
    ///
    /// A schema and tools are mutually exclusive in spirit rather than by rule:
    /// every caller of this field is a one-shot path (`complete`,
    /// `complete_responses`), and `run_turn` never sets it.
    pub format: Option<&'a ResponseFormat>,
    pub api_key: &'a str,
    /// `max_tokens` for this request, when the caller needs an output ceiling.
    ///
    /// `None` for every ordinary turn, so an interactive reply is not truncated. A
    /// swarm attempt sets it, to make a looping worker's ceiling failure visible.
    pub max_output_tokens: Option<u32>,
}

/// How a dialect wants to be authorized, returned rather than applied because the
/// caller owns the `RequestBuilder`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Authorization {
    /// `Authorization: Bearer <key>`; an empty key means "no header at all", which
    /// is what a local endpoint that needs no credential expects.
    Bearer(String),
    /// `x-api-key: <key>` plus `anthropic-version: <version>`.
    Anthropic { key: String, version: String },
    /// `x-goog-api-key: <key>`, and `?alt=sse` for a streamed request.
    Gemini { key: String },
}

impl Authorization {
    /// A bearer token, or none when the key is blank.
    pub(crate) fn bearer(key: &str) -> Self {
        Authorization::Bearer(key.to_string())
    }

    /// Applies this authorization to a request.
    pub(crate) fn apply(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
            // An empty key is *not* sent: `Bearer ` with nothing after it is a
            // malformed header, where no header at all works.
            Authorization::Bearer(key) if key.is_empty() => request,
            Authorization::Bearer(key) => request.bearer_auth(key),
            Authorization::Anthropic { key, version } => {
                let request = request.header("anthropic-version", version);
                if key.is_empty() {
                    request
                } else {
                    request.header("x-api-key", key)
                }
            }
            Authorization::Gemini { key } if key.is_empty() => request,
            Authorization::Gemini { key } => request.header("x-goog-api-key", key),
        }
    }
}

/// A request that has been built: where it goes, what it says, and how it is
/// authorized.
///
/// Boxed behind [`Wire::plan`] so the transport loop never learns which dialect it
/// carries. Object-safe and owned, so `run_turn` stays `Send`.
pub(crate) trait Plan: Send + Sync {
    fn url(&self) -> &str;
    fn body(&self) -> &Value;
    fn auth(&self) -> Authorization;
}

/// One dialect, as the transport sees it.
pub(crate) trait Wire: Send + Sync {
    /// Builds the request for one round of the tool loop.
    fn plan(&self, request: Request<'_>) -> Result<Box<dyn Plan>, Failure>;

    /// Decodes a complete (non-streamed) reply body.
    fn decode(&self, body: &str) -> Result<(ChatResponseMessage, Option<TokenUsage>), Failure>;

    /// Starts an SSE decoder for one streamed reply.
    fn streamer<'a>(
        &self,
        thinking: bool,
        observer: &'a mut dyn ChatObserver,
    ) -> Box<dyn Streamer + 'a>;
}

/// The [`Wire`] value for a dialect. Every caller — the turn loop, the one-shot
/// completion, compaction — goes through this, so a fourth dialect is one arm here
/// plus its module.
pub(crate) fn wire_for(dialect: Dialect) -> &'static dyn Wire {
    match dialect {
        Dialect::OpenAi => openai::wire(),
        Dialect::Responses => responses::wire(),
        Dialect::Anthropic => anthropic::wire(),
        Dialect::Gemini => gemini::wire(),
    }
}

/// Whether a provider refused the request *because of the output format*, rather
/// than because the request was wrong in general.
///
/// Not every endpoint speaks structured output — an OpenAI-compatible gateway, an
/// older Anthropic model, a Gemini preview — and `/dream` and `/memorize` cannot
/// afford to fail there, since their parsers already tolerate prose or fenced JSON.
/// The match is on *field names*, not the status alone: a plain `400` must not be
/// retried, or a bad model name would be sent twice.
pub(crate) fn format_rejected(failure: &Failure) -> bool {
    // Anything that is not a generic `Other` is already something more specific — a
    // rate limit, a bad key, a context overflow — none of which is an unknown schema.
    let Failure::Other { status, body } = failure else {
        return false;
    };
    if !matches!(*status, 400 | 404 | 422) {
        return false;
    }
    let body = body.to_ascii_lowercase();
    const FIELDS: [&str; 6] = [
        "response_format",
        "json_schema",
        "output_config",
        "responsemimetype",
        "responseschema",
        "text.format",
    ];
    FIELDS.iter().any(|field| body.contains(field))
}

/// Whether a provider refused the request *because* `/chat/completions` is gone on
/// that gateway, so the turn should switch to the Responses API and retry.
///
/// Gateways that retire the chat endpoint answer
/// `400 {"error":{"code":"chat_completions_disabled", …}}`. The match is on the body
/// as well as the status, because switching dialects on a plain `400` (a malformed
/// request) would hide the real error behind a second, different failure.
pub(crate) fn chat_completions_disabled(failure: &Failure) -> bool {
    // A gateway that removed the route answers `404`, which is classified as
    // `NotFound`, so both variants are read.
    let (status, body) = match failure {
        Failure::Other { status, body } | Failure::NotFound { status, body } => (*status, body),
        _ => return false,
    };
    if !matches!(status, 400 | 404 | 405) {
        return false;
    }
    let body = body.to_ascii_lowercase();
    if body.contains("chat_completions_disabled")
        || body.contains("chat_completions_not_supported")
        || body.contains("chat completions is not supported")
    {
        return true;
    }
    let mentions_chat = body.contains("chat/completions") || body.contains("chat completions");
    // Some gateways refuse with a generic `404 unsupported_endpoint` and spell the
    // reason only in prose. Match that together with the chat endpoint or its
    // Responses replacement, so an unrelated 404 is still not a retired route.
    let mentions_replacement = mentions_chat || body.contains("responses");
    let unsupported = body.contains("unsupported_endpoint")
        || body.contains("unsupported")
        || body.contains("does not support")
        || body.contains("not supported")
        || body.contains("only supports")
        || body.contains("不支持");
    if mentions_replacement && unsupported {
        return true;
    }
    status == 404
        && mentions_chat
        && (body.contains("not found") || body.contains("no such") || body.contains("disabled"))
}

/// Builds one round's request from a turn's live state.
///
/// A free function rather than a method on `Wire` because every dialect needs the
/// same session-derived values plus the same options, and threading six arguments
/// through three `plan` implementations is how they drift.
///
/// `format` is `None` for the chat turn: a tool loop feeds a *tool call* back, so a
/// schema there would answer in a shape the loop cannot execute.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dialect_plan(
    wire: &dyn Wire,
    model: &str,
    base_url: &str,
    history: &[ChatMessage],
    options: &chat_protocol::SessionOptions,
    tools: &[ToolSpec],
    format: Option<&ResponseFormat>,
    api_key: &str,
) -> Result<Box<dyn Plan>, Failure> {
    dialect_plan_with_cap(
        wire, model, base_url, history, options, tools, format, api_key, None,
    )
}

/// [`dialect_plan`] with an explicit output ceiling, for the caller that needs one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dialect_plan_with_cap(
    wire: &dyn Wire,
    model: &str,
    base_url: &str,
    history: &[ChatMessage],
    options: &chat_protocol::SessionOptions,
    tools: &[ToolSpec],
    format: Option<&ResponseFormat>,
    api_key: &str,
    max_output_tokens: Option<u32>,
) -> Result<Box<dyn Plan>, Failure> {
    wire.plan(Request {
        model,
        base_url,
        messages: history,
        stream: options.stream,
        thinking: options.thinking,
        effort: options.effort.filter(|_| options.thinking),
        reasoning_adapter: options.reasoning_adapter,
        tools,
        tool_choice: &options.tool_choice,
        format,
        api_key,
        max_output_tokens,
    })
}

/// What one building block of a conversation is, as far as every dialect is
/// concerned. The three APIs disagree about *how* to spell each of these, not about
/// which ones exist.
pub(crate) enum Turn<'a> {
    /// A system message. OpenAI keeps it inline; Anthropic and Gemini hoist it.
    System(#[allow(dead_code)] &'a ChatMessage),
    /// A user message, possibly with images.
    User(&'a ChatMessage),
    /// An assistant message: its text, its reasoning, and any tool calls it asked
    /// for.
    Assistant(&'a ChatMessage),
    /// One tool result, keyed to the call it answers.
    ToolResult {
        id: &'a str,
        name: &'a str,
        content: &'a str,
    },
}

/// The pieces a request needs from a history, grouped the way every dialect needs
/// them. Grouping first, spelling second, so the three converters cannot disagree
/// about ordering.
pub(crate) struct Conversation<'a> {
    /// The system prompt, concatenated. Empty when the history has none.
    pub system: String,
    /// Everything else, in order.
    pub turns: Vec<Turn<'a>>,
}

impl<'a> Conversation<'a> {
    /// Groups a history into the shape the dialects convert from.
    ///
    /// Two normalizations happen here rather than three times over: the system
    /// prompt is hoisted for the dialects that cannot keep it inline, and a tool
    /// result's name is resolved once from the assistant turn that asked for it.
    pub fn new(messages: &'a [ChatMessage], hoist_system: bool) -> Self {
        let system = messages
            .iter()
            .filter(|message| message.is_system())
            .filter_map(|message| message.content.clone())
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut turns = Vec::with_capacity(messages.len());
        for message in messages {
            if message.is_system() && hoist_system {
                continue;
            }
            if message.is_system() {
                turns.push(Turn::System(message));
            } else if message.is_user() {
                turns.push(Turn::User(message));
            } else if message.is_assistant() {
                turns.push(Turn::Assistant(message));
            } else if message.is_tool() {
                let id = message.tool_call_id.as_deref().unwrap_or_default();
                turns.push(Turn::ToolResult {
                    id,
                    name: name_for(messages, id),
                    content: message.content.as_deref().unwrap_or_default(),
                });
            }
            // Any other role is skipped rather than guessed at: inventing a spelling
            // would corrupt the turn structure all three dialects validate.
        }
        Self { system, turns }
    }
}

/// The tool name behind a `tool_call_id`, from the assistant turn that made the
/// call. Empty when the id is unknown.
fn name_for<'a>(messages: &'a [ChatMessage], id: &str) -> &'a str {
    if id.is_empty() {
        return "";
    }
    messages
        .iter()
        .filter_map(|message| message.tool_calls.as_ref())
        .flatten()
        .find(|call| call.id == id)
        .map(|call| call.function.name.as_str())
        .unwrap_or("")
}
