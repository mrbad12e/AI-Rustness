# Providers and wire dialects

**Status: implemented.** The harness speaks four provider protocols natively and
stores the dialect on the session row, so a resume keeps talking to the same
provider.

The point of supporting all four is not "coverage". A translating gateway
consistently drops `tool_use` blocks, reasoning content and `usage` — exactly
the three things this harness persists, prices and replays. A gateway that
forwards tools perfectly still cannot round-trip a `thinking` block's signature.

```
chat_protocol::Dialect
  openai     POST {base}/chat/completions      Authorization: Bearer …    choices[]
  responses  POST {base}/responses             Authorization: Bearer …    output[]
  anthropic  POST {base}/messages              x-api-key + version        content[] blocks
  gemini     POST {base}/models/{m}:generate    x-goog-api-key            candidates[]
```

OpenAI and `responses` are two shapes of one vendor: OpenAI serves both, and
many OpenAI-compatible gateways speak one or the other. A gateway that retires
`/chat/completions` answers it with `400 … "use /v1/responses" …`; the turn
loop recognises that and re-asks through the Responses shape rather than failing
the turn.

---

## Before you start: credentials

API keys live in `~/.agents/credential/config.json`, **not** in
`.agents/config.toml` and never in the repository:

```json
{
  "anthropic": {
    "type": "anthropic",
    "key": "sk-ant-…",
    "base_url": "https://api.anthropic.com/v1"
  },
  "gemini": {
    "type": "gemini",
    "key": "AIza…",
    "base_url": "https://generativelanguage.googleapis.com/v1beta"
  },
  "local": {
    "type": "openai",
    "key": "",
    "base_url": "http://localhost:11434/v1"
  }
}
```

`type` is explicit and stored per provider. Only the legacy spelling
`"openai-compatible"` (absent field) falls through to URL-based guessing;
`"openai"` and `"responses"` count as explicit choices. An unrecognised type is
treated as `openai`, never an error, so a typo in a hand-edited file does not
make a session unusable.

The dialect is resolved once and stored on the session row
(`sessions.dialect`, migration `013`, default `openai`). Request paths read the
row, never the config file — which is what makes a resume keep working after a
provider entry is edited, renamed or removed.

---

## First provider session (copyable)

```sh
# Start a one-shot session with an explicit provider and model
cargo run -- --provider anthropic --model claude-sonnet-4 \
  --prompt 'Summarize this repository in one paragraph'

# Resume the same session later (dialect, model and history are stored)
cargo run -- --resume <session-id> --prompt 'Now add a section on setup'
```

A terminal selects the full-screen TUI; piped stdin selects the line REPL;
`--prompt` sends one turn and exits.

## Choosing provider, model, and dialect

Resolution order (`Dialect::resolve`):

1. The provider's explicit `"type"` in `~/.agents/credential/config.json`.
2. Otherwise a guess from `base_url` — `anthropic.com`/`claude.ai` → Anthropic,
   `generativelanguage.googleapis.com`/`…googleapis.com` → Gemini.

Two deliberate exceptions:

- The **legacy constant does not count as explicit.** Before this feature the
  harness wrote `"type": "openai-compatible"` for every provider and ignored it,
  so honouring it would make URL inference unreachable for existing files. Only
  that spelling (and an absent field) falls through to the URL.
- `"openai"` **does** count: an OpenAI-compatible proxy in front of a Claude
  model has a URL that says nothing useful, and its whole point is that it
  speaks OpenAI. `"responses"` (also `responses-api`, `openai-responses`,
  `codex`) is written when a provider must be spoken through the Responses API;
  a URL cannot say that, so it is explicit only.

Interactively: `/provider` → `N`. The prompt asks for a name, base URL, adapter
(OpenAI-compatible, OpenAI Responses API, Anthropic Messages, or Gemini) and a
key. Choose the adapter the endpoint speaks, not the vendor whose model it
hosts. If `/models` fails or lists nothing, `/provider` asks for a model ID
directly rather than ending the switch.

A session created before a switch keeps working: only its first request after
the gateway changed pays one extra round trip.

---

## What each dialect translates

### OpenAI chat completions (`openai`)

Unchanged from before the feature, including the exact byte shape of a
text-only message. Images are rebuilt as a parts array; everything else
serializes through `ChatMessage`.

### OpenAI Responses API (`responses`)

A working conversation needs it because a growing number of OpenAI-compatible
gateways (and OpenAI itself) prefer it, and some retire `/chat/completions`
outright.

| Harness shape | Responses API |
| --- | --- |
| `role: "system"` message | top-level `instructions` |
| user/assistant message | an `input` **item** `{"type":"message","role":…,"content":…}` |
| `tool_calls[]` | a `function_call` item (`call_id`, `name`, `arguments`) |
| `role: "tool"` + `tool_call_id` | a `function_call_output` item with the same `call_id` |
| `tools[]` | flat `{"type":"function","name","parameters"}` |
| `response_format` | `text.format` |

Traps found by driving real requests through a loopback server:

- A call and its result are two sibling items correlated by `call_id`, paired
  positionally as well as by id. The module emits them in conversation order.
- A tool call is announced three times (`response.output_item.added`,
  `response.function_call_arguments.delta`, `response.output_item.done`). The
  done item is authoritative.
- Streaming is named events (`response.output_text.delta`, `response.completed`,
  …); the shared framing switches on the payload's `type`, so a gateway that
  omits `event:` lines still decodes.
- A bare `400 chat_completions_disabled` is not the only refusal — some
  gateways answer `404` for the removed route. The detector reads the body of a
  `400`/`404`/`405` for both; an ordinary `400` (a wrong model name) stays an
  ordinary `400`.

### Anthropic Messages (`anthropic`)

| Harness shape | Messages API |
| --- | --- |
| `role: "system"` message | top-level `system` field — a `system` role in `messages` is a 400 |
| `role: "tool"` + `tool_call_id` | a `tool_result` block inside a `user` turn |
| `tool_calls[].function.arguments` (JSON string) | `tool_use` block with `input` as an object |
| `thinking: true` | `thinking: {type: "enabled", budget_tokens: …}` |
| — | `max_tokens` is **required** |

Traps (all produce a 400, not a degraded answer):

- `max_tokens` cannot be omitted and must exceed `budget_tokens` — they are
  coupled in `crates/chat/src/dialect/anthropic.rs`.
- Every call in an assistant turn must be answered in one user turn; the module
  merges consecutive tool results and a following user message into one turn.
- Reasoning is not replayed: a `thinking` block must be passed back
  byte-identical including its `signature`, which exists only in the streaming
  payload and is deliberately not persisted. Sending the text without it is a
  400, so the block is omitted.

### Gemini `generateContent` (`gemini`)

| Harness shape | Gemini |
| --- | --- |
| model in the body | model in the **path**: `/models/{m}:generateContent` |
| `?stream` body flag | `:streamGenerateContent?alt=sse` |
| `role: "system"` | `systemInstruction` |
| `role: "tool"` | `functionResponse` part inside a `user` content |
| `tool_calls[]` | `functionCall` parts (`name` + `args` object) |
| JSON Schema tools | `functionDeclarations`, capitalised `Schema` vocabulary |

Traps:

- Two roles only (`user`, `model`); everything else becomes `user`, and
  consecutive same-role contents are merged.
- `alt=sse` is not optional — without it the endpoint answers with a JSON array.
- `additionalProperties` does not exist; every tool spec sets it, so the specs
  are translated (`gemini::to_schema`) before forwarding.
- Thinking is a budget (`thinkingConfig.thinkingBudget` + `includeThoughts`);
  a thought part carries `thoughtSignature`, which this harness does not keep.

---

## Structured output

A caller can ask for a reply that follows a JSON Schema.
`chat_protocol::ResponseFormat` is the only thing a call site knows; each
dialect spells it:

| Dialect | Request field | Notes |
| --- | --- | --- |
| OpenAI chat completions | `response_format` | `{"type":"json_schema","json_schema":{"name","strict","schema"}}`; `name` required |
| OpenAI Responses API | `text.format` | same inner object, different nesting |
| Anthropic | `output_config.format` | `{"type":"json_schema","schema":…}`; no `name`, no schema-less mode |
| Gemini | `responseMimeType` + `responseSchema` | capitalised `Schema` vocabulary |

Three rules:

- **A schema is required, always.** A schema-less request would have to be
  silently dropped for one provider of four, so `ResponseFormat` always carries
  a schema.
- **Strict is opt-in.** `ResponseFormat::new` sets `strict: true`; use
  `ResponseFormat::lenient` (`strict: false`) when a field is genuinely optional.
- **Nothing in the tool loop asks for one.** Schema-constrained replies are
  one-shot completions the caller parses itself.

When an endpoint rejects the format field, `complete`/`complete_responses_as`
re-ask once **without** the format (`dialect::format_rejected`). A `400` that
mentions something else is not retried.

`/dream` declares `store::verdict_format()` (a lenient schema); the schema and
parser live side by side in `crates/store/src/dream.rs`.

---

## One-shot paths

| Function | Used by |
| --- | --- |
| `complete` | one-shot, tool-less: an agent's generated system prompt |
| `complete_responses` | `/compact`, `/dream`, `/memorize`, scheduled `propose` runs |

`complete_responses` posts to OpenAI's Responses API. Only the OpenAI dialects
have the endpoint, so it checks `Dialect::has_responses_endpoint` and falls
back to `complete` for Anthropic and Gemini — guessing a `/responses` URL there
would produce a 404 that reads as "the provider is down".

### Retired chat endpoints

When a session on `openai` gets a refusal naming chat completions or the
Responses API, `run_turn` changes the session's stored `dialect` to `responses`
(`store.update_provider`, so a resume keeps it) and retries the same turn.
The user sees a message saying what happened and why — a silent protocol
change is otherwise a mystery when `/provider` is checked later.

---

## Client identity (the `User-Agent`)

`reqwest` sends no `User-Agent` unless configured, and some gateways refuse a
request without a recognised one (`403 client_not_allowed`). Every
provider-facing client comes from `chat::http::client`, which sends one
identity for the whole process:

```toml
# .agents/config.toml — top level, either project or global
user_agent = "opencode/2.0.0"
```

Precedence: `HARNESS_USER_AGENT` (one run) > configured `user_agent` >
the harness's own `my-rust-harness/<version>`. The default names this harness
rather than copying an admitted client: a gateway that gates on identity should
see what it is talking to. A blank value is ignored.

The `403` is classified as `Failure::Auth`, like a bad key, so `retry.rs`
reports the two causes differently: `client_not_allowed` gets advice about the
header, not the key.

---

## Tests

| Where | What it pins |
| --- | --- |
| `crates/chat/test/chat/stream_tests.rs` | per-dialect SSE assembly, usage from two events, error frames |
| `crates/chat/test/cancel/dialects.rs` | a real `run_turn` per protocol against a loopback server |
| `crates/chat-protocol/src/dialect.rs` | spellings, URL guess, explicit-vs-legacy resolution |
| `crates/app/test/config_dialect.rs` | credential-file rules (legacy constant, explicit type, typo) |
| `crates/app/test/knowledge/schema.rs` | dream schema fields versus the parser |
| `crates/store/test/store/migrations.rs` | older database gains the `dialect` column as `openai` |

`crates/chat/test/cancel/dialects.rs` is the one to extend when a provider
misbehaves: it asserts on the **request the server received**, which is the only
way to prove where a field went.
