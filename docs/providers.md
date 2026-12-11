# Providers and wire dialects

The harness speaks three provider protocols natively. Which one a session uses is a
**stored value**, not a guess made per request.

```
chat_protocol::Dialect
  openai     POST {base}/chat/completions      Authorization: Bearer …    choices[]
  anthropic  POST {base}/messages              x-api-key + version        content[] blocks
  gemini     POST {base}/models/{m}:generate    x-goog-api-key            candidates[]
```

The point of having all three is not "support". It is that a **translating gateway
is not the same thing**: translation layers consistently drop `tool_use` blocks,
reasoning content and `usage`, which are exactly the three things this harness
persists, prices and replays. A gateway that forwards tools perfectly still cannot
round-trip a `thinking` block's signature.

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

That split is the whole design. Three copies of the retry policy is exactly the
drift `crates/chat/src/retry.rs` exists to prevent — it already happened once, when
the chat turn backed off 1s/2s/4s and `/models` backed off 250/500/1000ms and
ignored `Retry-After`.

### Adding a fourth dialect

1. `crates/chat-protocol/src/dialect.rs`: a variant, its `as_str`, its `label`, and
   the spellings `parse` accepts.
2. `crates/chat/src/dialect/<name>.rs`: a plan, a JSON decoder, a `Streamer`.
   A `StreamReader`-shaped accumulation is already provided
   (`stream::Assembled`) — reuse it, or you will re-derive `started()` wrongly and a
   half-streamed reply will be retried.
3. `wire_for` in `dialect/mod.rs`: one arm. The compiler points at it.
4. The `Authorization` variant, if the credential is not a bearer token.

Everything else — `run_turn`, `complete`, the one-shot summarizer, delegation — goes
through `wire_for` and needs no change. **If a call site needs a `match` on
`Dialect`, something is in the wrong place.**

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
  point is that it speaks OpenAI.

An unrecognised type is `openai`, never an error. A hand-edited JSON file with a typo
must not make a session unusable.

Then it is **stored on the session row** (`sessions.dialect`, migration `013`,
`DEFAULT 'openai'`). Request paths read the row, never the config file. That matters
for three cases:

- A **resume** after the provider entry was edited, renamed or removed — the row is
  the authority on what the conversation was talking to.
- `/models`, `/new` and `/clear`, which stay on the same endpoint and therefore on
  the same protocol.
- A **fallback** (`[[fallback]]` in `.agents/config.toml`), which is the one case
  where the protocol genuinely changes mid-session: `FallbackTarget` carries a
  `dialect`, and the turn loop writes it to the row with the new URL. A fallback to
  Gemini from an OpenAI-compatible primary is otherwise impossible.

A sub-agent follows the same rule (`SubagentTarget.dialect`): a child on a different
provider speaks *that* provider's protocol; a child on the same provider inherits the
parent's row value rather than re-resolving.

---

## What each dialect translates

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

---

## One-shot paths

`crates/chat/src/responses.rs` posts to OpenAI's Responses API
(`POST {base}/responses`) for `/compact`, `/dream` and `/memorize`. **Neither other
provider has an equivalent endpoint**, so `complete_responses` checks the session's
dialect and falls back to `complete` — the dialect's own tool-less chat shape — for
Anthropic and Gemini. Guessing a `/responses` URL there would produce a 404 that
reads as "the provider is down" rather than "that endpoint does not exist".

`crates/chat/src/complete.rs` (agent system-prompt generation) speaks the session's
dialect directly, and its cache key includes the dialect so two protocols cannot
collide on one entry.

`/models` stays an OpenAI-compatible endpoint in all cases: it is how a provider is
asked what it has, and a provider reached through a gateway exposes it there.

---

## Tests

| Where | What it pins |
| --- | --- |
| `crates/chat/test/chat/stream_tests.rs` | per-dialect SSE assembly: fragment keys, block indices, whole `parts`, usage from two events, error frames, positional ids |
| `crates/chat/test/cancel/dialects.rs` | a real `run_turn` against a loopback server per protocol — path, auth header, where the system prompt went, what a tool result is keyed by, translated tool declarations, `alt=sse`, a blocked prompt |
| `crates/chat-protocol/src/dialect.rs` | the spellings, the URL guess, explicit-vs-legacy resolution |
| `crates/app/test/config_dialect.rs` | the credential-file rules: legacy constant, explicit type, missing field, typo |
| `crates/store/test/store/migrations.rs` | an older database gains the column as `openai` |

`crates/chat/test/cancel/dialects.rs` is the one to extend when a provider misbehaves:
it asserts on the **request the server received**, which is the only way to prove
where a field went. A test that only inspects the decoded reply passes against a
request the provider would reject.

---

## Adding a provider

Interactive: `/provider` → `N`. The prompt asks for a name, a base URL and a key, and
writes `"type"` from the URL's guess (`save_provider_config`): `api.anthropic.com` is
answer enough to know which protocol to speak.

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
  }
}
```

`"type": "openai"` on that last one also works without the field — it is spelled out
because an explicit `openai` is how a proxy in front of a vendor-hosted model keeps
its own protocol.

`/doctor` reports the sandbox, the provider config, the database, MCP manifests and
model reachability; a provider whose base URL is not `http(s)` is a failed check, and
the dialect is visible in `/provider`'s listing (`name (protocol)`) and in the switch
message.