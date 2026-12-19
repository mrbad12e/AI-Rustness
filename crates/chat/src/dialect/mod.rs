//! One provider's wire format, as a value the transport can drive.
//!
//! Three things differ between the providers this harness speaks to:
//!
//! 1. **Where the request goes and how it is authorized.** OpenAI takes a bearer
//!    token at `/chat/completions`; Anthropic takes `x-api-key` plus a version
//!    header at `/messages`; Gemini takes `x-goog-api-key` and puts the model in
//!    the *path* at `/models/{model}:generateContent`.
//! 2. **How a conversation is spelled.** OpenAI is a flat message list with
//!    `role: "tool"` rows keyed by `tool_call_id`. Anthropic hoists the system
//!    prompt to a top-level `system` field and answers tool calls with
//!    `tool_result` *content blocks inside a user turn*. Gemini uses `contents[]`
//!    with `parts[]`, `functionCall`/`functionResponse` parts, and its own
//!    `schema` vocabulary for tools.
//! 3. **How a reply streams.** Three different accumulation strategies.
//!
//! [`Wire`] is the seam: the retry loop, the silence bounds, the cancellation and
//! the tool loop are shared ([`crate::send_request`], [`crate::run_turn`]), and a
//! dialect only supplies a [`Plan`] and a decoder. That is deliberate — three
//! copies of the retry policy is exactly the drift `crate::retry` exists to
//! prevent.
//!
//! ## Why a `Box<dyn Wire>` and not a match
//!
//! The request is built *before* the transport loop because a retry has to rebuild
//! it, and the reply is decoded *after* the loop ends. A `match` at each of those
//! two points would be fine, but it would also be the place a fourth dialect gets
//! half-added. One trait with three implementations is the smaller risk, and the
//! streaming decoder has to be a trait object anyway (its lifetime borrows the
//! observer).

use chat_protocol::{ChatMessage, ChatObserver, Dialect, ResponseFormat, TokenUsage};
use serde_json::Value;
use tools::ToolSpec;

use crate::retry::Failure;
use crate::stream::{ChatResponseMessage, Streamer};

pub(crate) mod anthropic;
pub(crate) mod gemini;
pub(crate) mod openai;
pub(crate) mod responses;

/// Everything one model request needs, in dialect-neutral terms.
///
/// A struct rather than positional arguments because all three constructors take
/// the same nine values and three call sites with nine `&str`s is how an argument
/// gets swapped without the compiler noticing.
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
    /// a caller that wants a parsed answer has no tool loop to feed it back into,
    /// which is why every caller of this field is a one-shot path (`complete`,
    /// `complete_responses`). Passing both is allowed and each dialect spells it,
    /// but `run_turn` never does.
    pub format: Option<&'a ResponseFormat>,
    pub api_key: &'a str,
    /// `max_tokens` for this request, when the caller needs an output ceiling.
    ///
    /// `None` for every ordinary turn: the dialects' own defaults are the largest
    /// window they document, and a target-shaped cap on an interactive turn would
    /// truncate long edits. A swarm attempt sets it, because a looping worker that
    /// reaches a provider's ceiling is the failure the cap exists to make visible.
    pub max_output_tokens: Option<u32>,
}

/// How a dialect wants to be authorized.
///
/// Returned rather than applied, because the caller owns the `RequestBuilder`. The
/// variants are the three shapes actually needed; a provider that wants OAuth would
/// add one, and the compiler would point at every place that has to decide.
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
            // malformed header, and the endpoints that need no credential reject it
            // where no header at all would have worked.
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
/// is carrying. Rebuilding is the retry's job, and it rebuilds by calling `plan`
/// again on the same [`Wire`] — so a retry cannot re-send an OpenAI body to an
/// Anthropic endpoint.
///
/// `Send + Sync` because the whole turn is spawned onto the async runtime by the
/// TUI's event loop, and a plan that borrowed a non-`Sync` observer would make
/// `run_turn` non-`Send` — which it is not: every field here is owned data.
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

/// The [`Wire`] value for a dialect.
///
/// The one place a dialect is turned into behaviour. Every caller — the turn loop,
/// the one-shot completion, compaction — goes through this, so adding a fourth
/// dialect is one arm here plus its module.
pub(crate) fn wire_for(dialect: Dialect) -> &'static dyn Wire {
    match dialect {
        Dialect::OpenAi => openai::wire(),
        Dialect::Responses => responses::wire(),
        Dialect::Anthropic => anthropic::wire(),
        Dialect::Gemini => gemini::wire(),
    }
}
/// What `dialect` accepts for effort, as one table a UI can report from.
///
/// The adapter argument only means something for the OpenAI-shaped dialect,
/// where the reasoning spelling is chosen separately from the transport; every
/// other dialect decides from the model alone.
pub(crate) fn effort_support(
    dialect: Dialect,
    base_url: &str,
    model: &str,
    reasoning_adapter: Option<chat_protocol::ReasoningAdapter>,
) -> chat_protocol::EffortSupport {
    match dialect {
        Dialect::OpenAi => openai::effort_support(base_url, model, reasoning_adapter),
        Dialect::Responses => chat_protocol::EffortSupport::EVERY,
        Dialect::Anthropic => anthropic::effort_support(model),
        Dialect::Gemini => gemini::effort_support(model),
    }
}

/// Whether a provider refused the request *because of the output format*, rather
/// than because the request was wrong in general.
///
/// This exists because not every endpoint speaks structured output. The three
/// dialects all spell it and this harness sends all three, but an
/// OpenAI-compatible gateway (vLLM, LM Studio, a corporate proxy), an older
/// Anthropic model, and a Gemini preview endpoint may each answer a `400` naming
/// the field they do not know — while everything else about the request is fine.
/// `/dream` and `/memorize` cannot afford to fail there: their parsers already
/// tolerate a prose or fenced-JSON answer, so the request is re-issued once
/// without the schema and the tolerant path takes over.
///
/// The match is on the *field names* rather than on the status alone, because a
/// plain `400` must not be retried: a bad model name would then be sent twice and
/// still fail, and the user would wait twice as long for the same error.
pub(crate) fn format_rejected(failure: &Failure) -> bool {
    // Anything that is not a generic `Other` is already classified as something
    // more specific — a rate limit, a bad key, a context overflow — and none of
    // those is a schema the endpoint does not know.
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
/// This is the shape several OpenAI-compatible gateways use when they retire the
/// chat endpoint:
///
/// ```text
/// 400 {"error":{"code":"chat_completions_disabled","message":"… use /v1/responses …"}}
/// ```
///
/// It is matched on the body rather than the status alone because `400` is also a
/// malformed request, and switching dialects on that would hide the real error
/// behind a second, different failure. A `404` that names the endpoint counts too:
/// a gateway that moved the path answers exactly that.
pub(crate) fn chat_completions_disabled(failure: &Failure) -> bool {
    // `404` is classified as `NotFound` by `Failure::from_status`, and a gateway
    // that removed the route answers exactly that, so both variants are read.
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
    // Some gateways refuse with a generic `404 unsupported_endpoint` and spell
    // the reason only in prose ("This service only supports the Responses API",
    // "does not support Chat Completions"). Match that together with the chat
    // endpoint or its Responses replacement so an unrelated 404 is still not
    // mistaken for a retired route.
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
/// same five session-derived values plus the same options, and threading six
/// arguments through three `plan` implementations is how they drift. The turn loop
/// calls this once per tool round; `plan` is what re-builds the body on a retry.
///
/// `format` is the structured-output schema, and it is `None` for the chat turn:
/// a tool loop feeds a *tool call* back, so asking for a schema there would have
/// the provider answer in a shape the loop cannot execute. Every caller that
/// passes `Some` is a one-shot completion that parses the reply itself.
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
/// concerned.
///
/// The three APIs disagree about *how* to spell each of these, but not about which
/// ones exist, so the conversion for each is written once and the spelling is left
/// to the dialect modules.
pub(crate) enum Turn<'a> {
    /// A system message. OpenAI keeps it inline; Anthropic and Gemini hoist it, and
    /// the field is kept so a dialect that wants the system text in place can read
    /// it without re-deriving it.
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
/// them.
///
/// This exists so the three converters cannot disagree about *ordering*: a
/// `tool_result` must follow the `tool_use` it answers, and an assistant's tool
/// calls must be in the same turn as its text. Grouping first, spelling second.
pub(crate) struct Conversation<'a> {
    /// The system prompt, concatenated. Empty when the history has none.
    pub system: String,
    /// Everything else, in order.
    pub turns: Vec<Turn<'a>>,
}

impl<'a> Conversation<'a> {
    /// Groups a history into the shape the dialects convert from.
    ///
    /// Two normalizations happen here rather than three times over:
    ///
    /// - **The system prompt is hoisted**, because two of the three dialects cannot
    ///   put it in the message list. It is *kept* in `turns` for OpenAI, which can.
    ///   `hoist_system` decides which.
    /// - **A tool result's name is resolved** from the assistant turn that asked for
    ///   it. Anthropic and Gemini both require the name to answer a call, and the
    ///   stored `tool` row carries only the id (`ChatMessage::tool_result`), so the
    ///   lookup is done once here instead of twice in two modules.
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
            // Any other role is skipped rather than guessed at: a role this harness
            // does not model has no spelling in any of the three dialects, and
            // inventing one would corrupt the turn structure they all validate.
        }
        Self { system, turns }
    }
}

/// The tool name behind a `tool_call_id`, from the assistant turn that made the
/// call. Empty when the id is unknown, which a dialect reports as best it can.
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
