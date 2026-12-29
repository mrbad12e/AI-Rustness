# Providers and wire dialects

The harness speaks four provider protocols natively. Which one a session uses is a
**stored value**, not a guess made per request.

```
chat_protocol::Dialect
  openai     POST {base}/chat/completions      Authorization: Bearer …    choices[]
  responses  POST {base}/responses             Authorization: Bearer …    output[]
  anthropic  POST {base}/messages              x-api-key + version        content[] blocks
  gemini     POST {base}/models/{m}:generate    x-goog-api-key            candidates[]
```

The point of having all of them is not "support". It is that a **translating gateway
is not the same thing**: translation layers consistently drop `tool_use` blocks,
reasoning content and `usage`, which are exactly the three things this harness
persists, prices and replays. A gateway that forwards tools perfectly still cannot
round-trip a `thinking` block's signature.

`openai` and `responses` are two shapes of *one* vendor, not two vendors: OpenAI
serves both, and many OpenAI-compatible gateways speak one or the other. A gateway
that retires `/chat/completions` answers it with
`400 {"error":{"code":"chat_completions_disabled", …"use /v1/responses"…}}`; the
turn loop recognises that (see [`docs/providers.md` § Retired chat
endpoints](#retired-chat-endpoints)) and re-asks through the Responses shape rather
than failing the turn.

---

## The seam

`crates/chat/src/dialect/` is one module per protocol behind two traits:

| Trait | Answers |
| --- | --- |
| `Wire` | which `Dialect` this is, `plan(Request)`, `decode(&str)`, `streamer(thinking, observer)` |
| `Plan` | `url()`, `body()`, `auth()` — one built request |

`crates/chat/src/stream.rs` owns everything they share: the retry loop, the two
silence bounds, the cancel-interruptible backoff, the SSE **framing** (`data:` lines,
`:` comments, `[DONE]`), and the accumulation buffer every decoder fills. A dialect
supplies a body, an `Authorization`, and two decoders.

That split is the whole design. Four copies of the retry policy is exactly the
drift `crates/chat/src/retry.rs` exists to prevent — it already happened once, when
the chat turn backed off 1s/2s/4s and `/models` backed off 250/500/1000ms and
ignored `Retry-After`.

### Adding another dialect

1. `crates/chat-protocol/src/dialect.rs`: a variant, its `as_str`, its `label`, the
   spellings `parse` accepts, and (if it has one) its own
   `after_chat_completions_disabled` fallback.
2. `crates/chat/src/dialect/<name>.rs`: a plan, a JSON decoder, a `Streamer`.
   A `StreamReader`-shaped accumulation is already provided
   (`stream::Assembled`) — reuse it, or you will re-derive `started()` wrongly and a
   half-streamed reply will be retried, or an empty one will not.
3. `wire_for` in `dialect/mod.rs`: one arm. The compiler points at it.
4. The `Authorization` variant, if the credential is not a bearer token.
5. If the provider spells structured output some other way, `Request::format` is
   already handed to your `plan` — translate `chat_protocol::ResponseFormat` there
   and nothing outside the module changes.

Everything else — `run_turn`, `complete`, the one-shot summarizer, delegation — goes
through `wire_for` and needs no change. **If a call site needs a `match` on
`Dialect`, something is in the wrong place.** The one deliberate exception is
`Dialect::after_chat_completions_disabled`, which answers "is there a second shape
this provider speaks" for the turn loop's recovery and lives on the enum because it
is a property of the protocol, not of a request.

---

## Where the dialect comes from

Resolution order, in `Dialect::resolve`:

1. The provider's explicit `"type"` in `~/.agents/credential/config.json`.
2. Otherwise a guess from its `base_url` — `anthropic.com`/`claude.ai` → Anthropic,
   `generativelanguage.googleapis.com`/`…googleapis.com` → Gemini.

Two deliberate exceptions:

- The **legacy constant does not count as explicit.** Before this feature the
  harness wrote `"type": "openai-compatible"` for *every* provider and then ignored
  the field, so honouring it would make URL inference unreachable for exactly the
  credential files that already exist. Only that one spelling (and an absent field)
  falls through to the URL.
- `"openai"` **does** count, because it is the escape hatch: an OpenAI-compatible
  proxy in front of a Claude model has a URL that says nothing useful, and its whole
  point is that it speaks OpenAI. `"responses"` (also `responses-api`,
  `openai-responses`, `codex`) is written when a provider must be spoken to through
  the Responses API; a URL cannot say that, so it is explicit only.

An unrecognised type is `openai`, never an error. A hand-edited JSON file with a typo
must not make a session unusable.

Then it is **stored on the session row** (`sessions.dialect`, migration `013`,
`DEFAULT 'openai'`). Request paths read the row, never the config file. That matters
when switching models or resuming a session:

- A **resume** after the provider entry was edited, renamed or removed — the row is
  the authority on what the conversation was talking to.
- `/models`, `/new` and `/clear`, which stay on the same endpoint and therefore on
  the same protocol.
- `/models` and `/provider` keep the current session. If a model becomes unavailable,
  switch and send `continue`. The next request includes the existing conversation,
  tool calls and results, subject to normal context limits and compaction. Switching
  does not automatically retry the failed request. **Changing providers sends this
  context to the new provider on the next turn.** Use `/new` before switching if
  you don't want to share the previous transcript.
- A **fallback** (`[[fallback]]` in `.agents/config.toml`): `FallbackTarget` carries a
  `dialect`, and the turn loop writes it to the row with the new URL. A fallback to
  Gemini from an OpenAI-compatible primary is otherwise impossible.
- A **retired `/chat/completions`** (see [Retired chat
  endpoints](#retired-chat-endpoints)): the turn loop writes `responses` to the row
  as soon as the gateway says the chat endpoint is gone, so the next request — and
  every resume — uses the endpoint that works.

A sub-agent follows the same rule (`SubagentTarget.dialect`): a child on a different
provider speaks *that* provider's protocol; a child on the same provider inherits the
parent's row value rather than re-resolving.

---

## What each dialect translates

### Chat Completions reasoning adapters

`crates/chat/src/dialect/openai/reasoning.rs` translates the current session's
thinking switch and optional effort on every request, including child sessions.
Thinking is off, but the TUI displays the saved effort beside the switch and marks provider mapping as `requested→effective`; when thinking is off, the level is explicitly labelled saved rather than active. OpenAI
`reasoning_effort` levels and other vendor vocabularies are model-dependent. The
harness's canonical names are accepted only when the provider/model pair is listed
in the effort metadata; otherwise no named effort is offered and the provider's
own default is used.

| Model | Request controls |
| --- | --- |
| `nvidia/nemotron-3.5-super-vl-120b-a12b` and listed local variants | `chat_template_kwargs.enable_thinking`; low and medium set `medium_effort: true`, high and above set it to false, default omits it; off disables thinking |
| Original hybrid `Qwen/Qwen3-*` IDs listed in the adapter | `chat_template_kwargs.enable_thinking` only |
| `deepseek-ai/DeepSeek-V3.1` (or any `deepseek` host) | `chat_template_kwargs.thinking` plus the metadata-resolved `reasoning_effort` |
| Native OpenAI `gpt-*` models at `https://api.openai.com/v1` | `reasoning_effort` for a metadata-resolved level; off sends `none`, default omits the field |
| Other combinations | Legacy `chat_template_kwargs.thinking`; a metadata-resolved level is also sent as `reasoning_effort` |

The adapter selects the wire shape and translates the resolved level (for example, a token budget versus a provider field); it does not decide which levels a model supports. Missing entries use the provider's own default when thinking is enabled.

The [Nemotron template](https://huggingface.co/nvidia/NVIDIA-Nemotron-3.5-Super-VL-120B-A12B-BF16/blob/main/chat_template.jinja)
describe template controls, not guarantees that a gateway forwards them.
OpenAI Responses uses the metadata-resolved effort under `reasoning.effort`.
Both streamed deltas and full messages accept `reasoning_content` and `reasoning`;
nonempty `reasoning_content` takes precedence so duplicated text appears once.

### Anthropic Messages

| Harness shape | Messages API |
| --- | --- |
| `role: "system"` message | top-level `system` field — a `system` role in `messages` is a 400 |
| `role: "tool"` + `tool_call_id` | a `tool_result` block **inside a `user` turn** |
| `tool_calls[].function.arguments` (JSON *string*) | `tool_use` block with `input` as an **object** |
| `thinking: true` | `thinking: {type: "enabled", budget_tokens: …}` |
| — | `max_tokens` is **required** |

Traps, all of which produce a 400 rather than a degraded answer:

- **`max_tokens` cannot be omitted**, and `max_tokens` must exceed
  `budget_tokens`. The two are coupled in `crates/chat/src/dialect/anthropic.rs`
  (`MAX_TOKENS`, `THINKING_BUDGET`) precisely so a budget can never invalidate the
  request.
- **Every call in an assistant turn must be answered in one user turn.** The module
  merges consecutive tool results *and* a following user message (which is what the
  attached `read_image` image is) into one turn, because that image has to land after
  the results it belongs with.
- **Reasoning is not replayed.** A `thinking` block must be passed back
  byte-identical including its `signature`, which only ever exists in the streaming
  payload and which `history_from_stored` deliberately does not persist. Sending the
  text without it is a 400, so the block is omitted. The model does not need its own
  earlier reasoning; the tool results carry what happened.
- `tool_choice`: the harness's `required` is this API's `any`.

### Gemini `generateContent`

| Harness shape | Gemini |
| --- | --- |
| model in the body | model in the **path**: `/models/{m}:generateContent` |
| `?stream` body flag | `:streamGenerateContent?alt=sse` |
| `role: "system"` | `systemInstruction` |
| `role: "tool"` | `functionResponse` part inside a `user` content |
| `tool_calls[]` | `functionCall` parts (`name` + `args` object) |
| JSON Schema tools | `functionDeclarations` with the capitalised `Schema` vocabulary |

Traps:

- **Two roles only**: `user` and `model`. Everything that is not the model's turn
  becomes `user`, and consecutive same-role contents are merged.
- **`alt=sse` is not optional.** Without it the streaming endpoint answers with a
  JSON *array*, which cannot be decoded incrementally.
- **A `functionResponse` is correlated by tool `name`**, not by id — the name is
  what the API requires. An id is sent as well, because newer models emit one and
  that is the only way two parallel calls to the same function stay apart.
- **JSON Schema is rejected.** `additionalProperties` does not exist here and the
  `type` names are capitalised (`OBJECT`, `STRING`, …). Every tool spec in
  `crates/tools` sets `additionalProperties`, so forwarding them verbatim fails on
  *every* tool — hence `gemini::to_schema`.
- **Thinking is a budget**, `thinkingConfig.thinkingBudget` plus
  `includeThoughts`; a thought part arrives marked `thought: true` rather than typed.
- Reasoning is not replayed here either: a thought part carries a
  `thoughtSignature` this harness does not keep.

### OpenAI-compatible

Unchanged from before the feature, deliberately — including the exact byte shape of a
text-only message. `ChatMessage`'s own `Serialize` produces it and the request cache
keys on those bytes; only an image-bearing message is rebuilt as a parts array.

### OpenAI Responses API

`crates/chat/src/dialect/responses.rs`. A working conversation needs it because a
growing number of OpenAI-compatible gateways (and OpenAI itself) prefer it and some
retire `/chat/completions` outright.

| Harness shape | Responses API |
| --- | --- |
| `role: "system"` message | top-level `instructions` |
| user/assistant message | an `input` **item** `{"type":"message","role":…,"content":…}` |
| `tool_calls[]` | a `function_call` item (`call_id`, `name`, `arguments`) |
| `role: "tool"` + `tool_call_id` | a `function_call_output` item with the same `call_id` |
| `tools[]` | flat `{"type":"function","name","parameters"}`, no inner `function` object |
| `response_format` | `text.format` (see below) |
| `choices[0].message` | `output[]` items; text lives in `message` items' `output_text` parts |

Traps, all found by driving a real request through a loopback server:

- **A call and its result are two sibling items**, correlated by `call_id`. The order
  matters as well as the id: this API pairs them positionally too, so the module
  emits them in conversation order rather than grouping all calls behind the text.
- **A tool call is announced three times.** `response.output_item.added` carries its
  `item_id`/`call_id`/`name`, `response.function_call_arguments.delta` streams
  argument fragments keyed by `item_id`, and `response.output_item.done` carries the
  complete `arguments`. The done item is authoritative: a gateway that sends no deltas
  still produces a usable call.
- **Streaming is named events** (`response.output_text.delta`,
  `response.completed`, …) rather than a `choices[]` delta, and `response.completed`
  is where `usage` arrives. The shared framing ignores the `event:` name and switches
  on the payload's own `type`, so a gateway that omits `event:` lines still decodes.
- **A bare `400 chat_completions_disabled` is not the only refusal.** Some gateways
  answer `404` for the removed route; `dialect::chat_completions_disabled` reads the
  body of a `400`/`404`/`405` for both, and nothing else — an ordinary `400` (a wrong
  model name) must stay an ordinary `400`, or it would start a dialect switch that
  reports a second, unrelated failure.

#### Retired chat endpoints

The refusal is not always spelled `chat_completions_disabled`: some gateways return a
generic `404 unsupported_endpoint` and put the reason only in prose ("This service only
supports the Responses API", "does not support Chat Completions"). The detector accepts
that when the body names chat completions or the Responses API and says the endpoint is
unsupported/disabled; an unrelated 404 still stays an ordinary 404.

When a session on `openai` gets that refusal, `run_turn` changes the session's stored
`dialect` to `responses` (`store.update_provider`, so a resume keeps it) and retries
the same turn. The one-shot paths (`complete`, `complete_responses`) do the same
switch in memory so `/compact`, `/dream` and an agent's generated prompt work even if
they run first; the turn persists it on its next request. The message the user sees
says what happened and why, because a silent protocol change is otherwise a mystery
when `/provider` is checked later.

A session created *before* the switch keeps working: it is only its first request
after the gateway changed that pays one extra round trip.

---

## Structured output

A caller can ask for a reply that follows a JSON Schema. `chat_protocol::ResponseFormat`
is the only thing a call site knows; each dialect spells it, because the providers
disagree about everything except the idea:

| Dialect | Request field | Notes |
| --- | --- | --- |
| OpenAI chat completions | `response_format` | `{"type":"json_schema","json_schema":{"name","strict","schema"}}`; `name` is **required** |
| OpenAI Responses API | `text.format` | the same inner object, **not** a top-level `response_format` — different nesting, not a rename |
| Anthropic | `output_config.format` | `{"type":"json_schema","schema":…}`; no `name`, and **no schema-less mode at all** |
| Gemini | `generationConfig.responseMimeType` + `responseSchema` | the capitalised `Schema` vocabulary the tool declarations already use |

Three rules hold it together:

- **A schema is required, always.** OpenAI and Gemini both have a JSON mode without
  one; Anthropic does not, so a schema-less request would have to be silently dropped
  for one provider of four. Rather than a feature that quietly does nothing
  somewhere, `ResponseFormat` always carries a schema.
- **Strict is opt-in.** `ResponseFormat::new` sets `strict: true`, which on OpenAI
  *requires* every property to be `required` — a schema with a genuinely optional
  field (a `reason` only a discard carries) cannot use it. `ResponseFormat::lenient`
  sends `strict: false`, and the callers that use it keep a conservative parser.
- **Nothing in the tool loop asks for one.** A tool-calling turn feeds a tool call
  back, so a schema-constrained reply has nothing the loop can execute. Every
  `Some(format)` call site is a one-shot completion that parses the answer itself.

Translation happens inside the dialect, so a caller writes plain JSON Schema:

- `gemini::to_schema` — capitalised type names, `additionalProperties` dropped (it
  does not exist there and is a `400` on every tool spec otherwise).
- `anthropic::json_schema_for` — repairs the two things its compiler refuses, both
  recursively: an object with `properties` but no `required` (gets `required: []`),
  and an open object (gets `additionalProperties: false`).

### When an endpoint does not support it

`response_format` is opt-in per provider in practice: an OpenAI-compatible gateway,
an older model, or a preview endpoint may reject the field while everything else
works. `complete` and `complete_responses_as` therefore **re-ask once without the
format** when the failure names the format field (`dialect::format_rejected`: a
`400`/`404`/`422` whose body mentions `response_format`, `json_schema`,
`output_config`, `responseMimeType`, `responseSchema` or `text.format`). A `400` that
mentions something else is **not** retried — a wrong model name would fail
identically, twice as slowly.

That fallback shape is a `200` with an error body on some gateways, so the status is
what decides: a `200` carrying an error object is a decode failure, which is never
retried.

The cache key covers the schema (`ResponseFormat::cache_key`), so a request that
asked for JSON is never served an entry cached for prose — and a response that came
back *without* the schema is not cached under the schema's key.

### The one caller today

`/dream` (`crates/app/src/dream.rs`) declares `store::verdict_format()`: a lenient
schema whose field names are exactly the ones `store::parse_json_verdicts` already
reads. The schema lives beside the parser in `crates/store/src/dream.rs` because the
two must agree — a renamed field would be a reply that complies perfectly and parses
to nothing, which `/dream` reports as a failed pass.
`crates/app/test/knowledge/schema.rs` pins that agreement.

`/memorize` and `/compact` still ask in prose: their plans are multi-line rewrites
whose fields are free text, so the schema would add little over the line format they
already parse.

---

## One-shot paths

Two functions serve every non-conversational request:

| Function | Used by |
| --- | --- |
| `complete` | one-shot, tool-less: an agent's generated system prompt |
| `complete_responses` | one-shot against `/responses`: `/compact`, `/dream`, `/memorize`, a scheduled `propose` run |

`crates/chat/src/responses.rs` posts to OpenAI's Responses API
(`POST {base}/responses`) for `/compact`, `/dream` and `/memorize`. **Neither other
provider has an equivalent endpoint**, so `complete_responses` checks the session's
dialect and falls back to `complete` — the dialect's own tool-less chat shape — for
Anthropic and Gemini. Guessing a `/responses` URL there would produce a 404 that
reads as "the provider is down" rather than "that endpoint does not exist". Both
OpenAI dialects (`openai` and `responses`) have the endpoint, so the question is
`Dialect::has_responses_endpoint`, not "is it `OpenAi`".

`complete_responses_as` is the same call with a `ResponseFormat`; `complete_responses`
is that with `None`, so no existing caller changed shape. A caller that wants a
machine-readable answer uses the `_as` form and its schema is built by whichever
endpoint the session ends up on.

`crates/chat/src/complete.rs` (agent system-prompt generation) speaks the session's
dialect directly, and its cache key includes the dialect so two protocols cannot
collide on one entry.

`/models` asks `GET {base}/models` for every dialect, because each provider answers
that path with the same `{"data":[{"id":…}]}` body (Anthropic's is at
`https://api.anthropic.com/v1/models`). The credential headers follow the dialect,
though: Anthropic requires `x-api-key` plus `anthropic-version`, not a bearer token,
so `app::models` sends those for `Dialect::Anthropic` and a bearer token otherwise —
a bearer-only request is a `401` there. `fetch_models` takes the `Dialect` for that
reason; callers pass it from the stored session row (`Dialect::parse(&session.dialect)`)
or the provider's configured type. Anthropic's `max_input_tokens` on each model is
read as a context-window hint. `/models` is still optional in practice — a gateway
may refuse it while serving chat, which is why `/provider` and `/models` fall back to
a manually entered model ID.

---

## Client identity (the `User-Agent`)

`reqwest` sends **no** `User-Agent` unless one is configured, and some gateways in
front of an OpenAI endpoint refuse a request without a recognised one:

```text
403 {"error":{"code":"client_not_allowed",
             "message":"Error error erro"}}
```

That gate reads the header and nothing else — the same key and body answer `200` with
any admitted string and `403` with none — so it is not a credential problem and no
request field can satisfy it. It is why every provider-facing client comes from
`chat::http::client`, which sends one identity for the whole process (a turn, its
`/models` lookup, its compaction and `/doctor`'s probe cannot present different ones).

```toml
# .agents/config.toml — either the project's or ~/.agents/config.toml
user_agent = "opencode/2.0.0"
```

Precedence is `HARNESS_USER_AGENT` (one run) > configured `user_agent` > the
harness's own `my-rust-harness/<version>`. The default deliberately names this
harness rather than copying an admitted client: a gateway that gates on identity
should see what it is talking to, and a relay that only admits named clients has to
be told which one it thinks this is. A blank value is ignored.

The `403` is classified as `Failure::Auth`, like a bad key, so `retry.rs` inspects the
body and reports the two causes differently: `client_not_allowed` gets advice about
the header, not the key.

### Gateways that only answer streamed requests

A second, unrelated rule of the same kind: some relays refuse non-streamed
requests. The refusal is not always specific — `403 batch_processing_not_allowed`
and `"Error error error"` are two spellings, and one relay answers
`400 {"error":{"message":"Upstream request failed","type":"upstream_error"}}`,
which no schema or other field fallback can recognise.

Every request the harness sends is streamed, including the **one-shots** —
`/compact`, `/dream`, `/memorize`, a scheduled `propose` run, an agent's generated
system prompt and a structured plan. `complete` and `complete_responses` ask for a
stream and reassemble the deltas, because a background job has no user to retry a
refused request. Nothing has to be configured for such a relay; it is the reason
the one-shots are not cheaper non-streamed calls.

A relay can also answer `200` with an SSE error event carrying no numeric status,
for example `{"error":{"message":"Upstream request failed","type":"upstream_error"}}`.
Before any delta has been forwarded the retry policy treats that like a transient
pre-output stream failure and re-issues the request; once output has started it is
reported as unreadable so the partial reply is never duplicated. Retrying a
status-less error is bounded by the usual attempt budget, so a permanent failure
still surfaces after the backoff rather than looping forever.

---

## Tests

| Where | What it pins |
| --- | --- |
| `crates/chat/test/chat/stream_tests.rs` | per-dialect SSE assembly: fragment keys, block indices, whole `parts`, usage from two events, error frames, positional ids |
| `crates/chat/test/cancel/dialects.rs` | a real `run_turn` against a loopback server per protocol — path, auth header, where the system prompt went, what a tool result is keyed by, translated tool declarations, `alt=sse`, a blocked prompt; the Responses item shapes and named events; the switch when `/chat/completions` is disabled (and that an unrelated `400` is not); plus the four schema spellings, the re-ask without a schema when one is refused, and a one-shot that asks for a stream and reassembles it |
| `crates/chat-protocol/src/dialect.rs` | the spellings, the URL guess, explicit-vs-legacy resolution, and which dialects have a Responses fallback |
| `crates/chat-protocol/src/format.rs` | the response-format name alphabet, and that the cache key covers the schema |
| `crates/app/test/config_dialect.rs` | the credential-file rules: legacy constant, explicit type, missing field, typo |
| `crates/app/test/knowledge/schema.rs` | the dream schema's fields versus the parser that reads the reply |
| `crates/store/test/store/migrations.rs` | an older database gains the column as `openai` |
| `crates/chat/test/cancel/retry_tests.rs` | the retry policy end to end: a `429` recovers, a `Retry-After` past the clamp stops, a `401` is not retried, a connection reset **before any delta** is re-issued, and a status-less stream error before output recovers |

`crates/chat/test/cancel/dialects.rs` is the one to extend when a provider misbehaves:
it asserts on the **request the server received**, which is the only way to prove
where a field went. A test that only inspects the decoded reply passes against a
request the provider would reject.

---

## Adding a provider

Interactive: `/provider` → `N`. The prompt asks for a name, a base URL, an adapter
(OpenAI-compatible, OpenAI Responses API, Anthropic Messages, or Gemini) and a key.
The selected adapter is saved as the provider's explicit `"type"`; it is not inferred
from the URL. This matters for custom domains and gateways, where a base URL cannot
reliably identify the wire protocol. Choose the adapter the endpoint speaks, not the
vendor whose model it hosts. If the provider's `/models` request fails or lists
nothing (some gateways refuse `/models` while serving chat), `/provider` asks for a
model ID directly instead of ending the switch.

By hand, in `~/.agents/credential/config.json`:

```json
{
  "claude": {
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
  },
  "relay": {
    "type": "responses",
    "key": "sk-…",
    "base_url": "https://relay.example/v1"
  }
}
```

`"type": "openai"` on the `local` entry also works without the field — it is spelled
out because an explicit `openai` is how a proxy in front of a vendor-hosted model
keeps its own protocol. `"type": "responses"` is the spelling for a gateway whose
`/chat/completions` is gone or unhelpful; it cannot be inferred from a URL, so it has
to be explicit or discovered by the automatic switch.

## Per-model thinking levels

Optional capability metadata can be kept in `~/.agents/api.json` or `~/.agents/efforts.json`,
`<project>/.agents/efforts.json`, or a project-root `api.json`. The provider key is the
provider name in `~/.agents/credential/config.json`, and model keys must exactly match
the IDs returned by that provider's `/models` endpoint (or entered manually). This is a
lookup map: selecting `/provider`, then a model, then `/effort` uses the selected
provider/model pair to find its configured levels.

The compact direct-map format is recommended for `api.json`:

```json
{
  "localhost": {
    "models": {
      "my-model": { "efforts": ["low", "high"] }
    }
  },
  "localhost-2": {
    "models": {
      "another-model": { "efforts": ["minimal", "xhigh"] }
    }
  }
}
```

The older wrapped format (`{"providers": { ... }}`) remains accepted. Optional `docs`
URLs may be added to a model entry. Project entries override matching user entries.

Valid levels are `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, and `max`. The
registry controls TUI picker choices and status descriptions, and is authoritative for
named effort levels. Wire translation remains adapter-specific. Missing entries offer no
named levels: thinking can still be enabled, but the provider's own default is used.
Public catalogs such as
[models.dev](https://models.dev/api.json) and [OpenRouter's model catalog](https://openrouter.ai/api/v1/models)
expose reasoning metadata, but their IDs and vocabularies may not match a configured
endpoint. Check the linked provider/model documentation before adding entries.

`/doctor` reports the sandbox, the provider config, the database, MCP manifests and
model reachability; a provider whose base URL is not `http(s)` is a failed check, and
the dialect is visible in `/provider`'s listing (`name (protocol)`) and in the switch
message.
