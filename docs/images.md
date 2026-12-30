# Images: seeing them, making them

**Status: implemented on `feat/images` (feature branch).** This page is the
design record and the map: what the wire and storage actually do, why they are
shaped that way, and what is deliberately still missing.

## At a glance

| You want to… | Use |
| --- | --- |
| Attach an image to a message | `@shot.png` (any turn) |
| Read an image file | `read_image` |
| Generate an image | `generate_image` (writes a file; `ask_tool` by default) |

A model can look at an image: `@shot.png` in a message, or `read_image` for a
file it found or a command produced. A model can make one: `generate_image`
writes a picture and returns its path; the model can then `read_image` its own
output to check it. Pictures survive a resume and a `/export json` → `/import`
round trip. A terminal still cannot draw them, and nothing pretends otherwise.

- A model can look at an image: `@shot.png` in a message, or `read_image` for a file
  it found or a command produced.
- A model can make one: `generate_image` writes a picture and returns its path; the
  model can then `read_image` its own output to check it.
- Pictures survive a resume and a `/export json` → `/import` round trip.
- A terminal still cannot draw them, and nothing pretends otherwise.

## What a message is

The one structural change is in `chat-protocol`: `ChatMessage.content` is still the
**caption string**, and a new skipped field `parts: Vec<ContentPart>` carries the
images. A hand-written `Serialize` (`crates/chat-protocol/src/message.rs`) folds them
into the wire form:

```json
{"role":"user","content":"look at this"}
{"role":"user","content":[{"type":"text","text":"look at this"},
                          {"type":"image_url","image_url":{"url":"data:image/png;base64,…"}}]}
```

Why a parallel field rather than `content: Option<Content>`: every existing reader —
`content.as_deref()`, the transcript, `/rewind` previews, the FTS index, the request
cache — keeps working unchanged, and a message with no images serializes
**byte-identically** to what it did before. `crates/chat-protocol/test/wire.rs` pins
both shapes.

An image part is always a `data:` URL. A provider-hosted file would expire, and a
replayed session has no second request budget; the bytes are local, so the URL is
local.

## Where the bytes live

Binary content is **not** in SQLite. `message_assets` (migration 012) is a link
table, and the bytes sit in a content-addressed directory beside the database:

```
<db dir>/assets/<sha256>                 the bytes, one file per distinct content
message_assets(session_id, seq, sha256, mime, name, bytes)
messages.content TEXT                    the caption; FTS indexes this
```

A 2 MB PNG is ~2.7 MB as base64 in a `TEXT` column, which lands in the WAL, in every
`.db` backup, and in every `/export`. Content addressing also makes the same picture
mentioned twice, replayed, or folded by a rewind cost one file.

- `Store::put_asset` hashes, writes under a `.tmp-<pid>` name and renames, so a crash
  cannot leave a truncated file under a valid hash.
- SHA-256 is implemented in `crates/store/src/assets.rs` (NIST vectors pinned in the
  tests) rather than pulled in: it is the only hash needed, and the offline registry
  is not the place to discover a missing crate.
- `Store::asset_bytes` refuses anything that is not 64 hex characters, so a corrupt
  link cannot become a path traversal.
- A **missing file is not an error**: `load_messages` keeps the link with `data: None`
  and the history builder renders `[image unavailable: name]`. Deleting
  `~/.agents/assets` loses the pictures, not the sessions.
- `--gc-assets` deletes files no row names (plus stale `.tmp-` files). It is explicit
  rather than automatic because a second database in the same directory shares the
  asset store.

## How an image gets in

**1. `@shot.png`.** `mentions` classifies the file by its **first bytes**, not its
extension (a `.png` holding prose is a text file; a `.txt` starting with the PNG
signature is a picture), refuses anything over `MAX_IMAGE_BYTES` (8 MiB) by name, and
returns an `ImageRef` in `Expanded`. It never reads the body — that crate stays unable
to touch a session or a database. `repl::run_once_report` reads the bytes, stores them,
and `submit_turn_with_images` builds the message with the caption and
`store.append_message_with_assets`. The caption keeps `[image attached: …]`, so a
model that cannot see images still knows one was offered.

**2. `read_image`.** A tool returns a `String`, and no supported provider reliably
accepts an image inside `role: "tool"`, so the tool validates the file and says it was
attached; `chat::run_turn` then appends the bytes as a **user** message right after
the tool result. That is the awkward-but-portable half of the design, and it keeps
`execute_tool`'s contract, the 40k clip, and every provider that accepts images on a
user message. The bytes are read on the blocking worker that just validated the file,
so the path the policy approved and the bytes attached cannot differ.

**3. Not implemented: clipboard paste.** It needs a clipboard dependency for one
gesture, and the mention path already covers a file the user saved.

## How an image gets out

`generate_image` posts to `{base_url}/images/generations` with
`response_format: "b64_json"` over the harness's blocking `reqwest` (no multipart, no
new runtime), decodes the payload, and writes a file. The tool result is the **path**,
never the base64 — the 40k clip would corrupt it and the model should look at the
artifact instead.

The endpoint is configured separately from chat, because most chat providers are not
image providers:

```toml
# .agents/config.toml
[image]
provider = "openai"          # a name from ~/.agents/credential/config.json
model    = "gpt-image-1"     # required: a guessed name is a confusing 404
size     = "1024x1024"       # optional, this is the default
dir      = "generated"       # optional, relative to the launch directory
adapter  = "openai"          # optional: "openai" (default), "replicate", "nvidia"
# base_url = "…"             # optional: overrides the provider's base_url
```

The key and `base_url` come from the credential file, so an OpenAI-compatible image
endpoint costs no second credential. No `[image]` section means the tool refuses with
a sentence naming the section, rather than a 404. `src/main.rs` installs the config
through `tools::configure_images` at startup.

### Three adapters, never inferred from the URL

`adapter` is a **stored value**, for the same reason the chat dialects are: one endpoint
cannot be told from another by looking at it, and the shapes are unrelated rather than
variations of one API. `crates/tools/src/images/adapter.rs` holds one arm per adapter.

| `adapter` | Request | Picture arrives as |
| --- | --- | --- |
| `openai` | `POST <base>/images/generations`, `size` string, `response_format: b64_json` | `data[].b64_json` |
| `replicate` | `POST <base>/models/<owner>/<name>/predictions`, `Prefer: wait=60` | an output URL, fetched; or a `data:` URL |
| `nvidia` | `POST <base>/<model>`, `width`/`height` numbers | `artifacts[].base64` |

NVIDIA hosts chat and images on **different hosts** (`integrate.api.nvidia.com` and
`ai.api.nvidia.com/v1/genai`), and the credential file holds one base per provider, so
an NVIDIA setup names both:

```toml
[image]
provider = "nvidia"
model    = "black-forest-labs/flux-3-image-klein"
adapter  = "nvidia"
base_url = "https://ai.api.nvidia.com/v1/genai"
```

A serverless runner needs a credential entry for its API (`base_url =
"https://api.replicate.com/v1"`, key = the token):

```toml
[image]
provider = "replicate"
model    = "black-forest-labs/flux-schnell"   # owner/name, required by this adapter
adapter  = "replicate"
```

`size` is still the only size setting: `nvidia` splits `1024x1024` into `width`/`height`
and refuses a value that is not two positive integers; `openai` passes the string to the
provider; `replicate` **ignores** it, because every Replicate model defines its own
`input` schema and this adapter sends only the prompt. A model that needs other inputs
is not supported yet. NVIDIA's hosted `flux.1-*` endpoints reached end of life on
2026-12-06; `flux.2-klein-4b` and `flux-3-image-klein` answer today, and the provider's
message is quoted when a model name is wrong.

A prediction is a job: after `Prefer: wait=60` the reply is either the finished output
or an id, and the tool polls `GET <base>/predictions/<id>` every 2 s until the same
300 s deadline. A failed or canceled job reports the provider's own error text.

**NVIDIA's OpenAI-compatible page is about self-hosted NIM, not the hosted key.**
`docs.nvidia.com/nim/visual-genai/.../openai-image-generation` documents a container you
run yourself: `POST http://localhost:8000/v1/images/generations` with `model`, `size`,
`n: 1`, `response_format: b64_json`. The hosted catalog does **not** serve that path —
`integrate.api.nvidia.com/v1/images/generations` and `ai.api.nvidia.com/v1/images/…`
both answer 404, and the model's own `genai` endpoint rejects those fields with `422`
(`extra_forbidden`). So:

- **hosted key** → `adapter = "nvidia"` and `base_url = "https://ai.api.nvidia.com/v1/genai"`;
- **your own NIM container** → keep the default `adapter = "openai"`, set
  `base_url = "http://<host>:8000/v1"`, and use the container's model id. That path is
exactly the OpenAI shape, so a local NIM needs no new adapter — only the endpoint
override.

The native NIM route streams unless JSON is requested, so the `nvidia` adapter sends
`Accept: application/json`.

**Permissions:** `read_image` is `allow_tool` on the same path axis as `read_file`;
`generate_image` is `ask_tool` because it writes a file whose path the model chose.
A write grant is only effective when the path pattern matches the *resolved* absolute
path (`**/generated/*.png`, not `generated/*.png`).

**Cost:** provider-reported usage does not cover generations, which are billed per
image. The tool result says so explicitly; `/cost` will report only token spend.

## Budgets

`context::estimate_tokens` charges `IMAGE_TOKENS` (1200) per image part, a
conservative high-detail estimate, because no decoder gives dimensions and
under-reporting a budget is how a turn hits a hard context error. The summarization
transcript renders an image message as `USER: … [1 image(s) attached]` so compaction
does not claim the turn was empty, and never tries to fold a part into text.

`MAX_IMAGE_BYTES` is 8 MiB on both sides — the mention, the tool, and the import. An
oversized image is refused with its size, never truncated: a half PNG is not a smaller
picture.

## Export / import

JSON is the lossless format and the transcript version moved to **2**: each message
gains `images: [data-url]`, decoded back into the asset store on import (bytes before
the row, so a link never points at a file that was never stored). Markdown names the
pictures (`_[1 image(s) attached; … use JSON to keep them]_`) rather than carrying
them. An older binary refuses a version-2 file instead of silently dropping its
images.

## Sub-agents and unattended runs

- A child starts with a fresh history, so the parent's images are **not** in scope. A
  delegating model must pass a path, not "the screenshot I showed you".
- The parent sees only the child's final text; a child that generated an image reports
  its path.
- `--prompt` and schedules run with `DenyApprover`, so `generate_image` (an `ask`) fails
  closed and a mention that needs a grant fails closed. `read_image` is an allowed read
  and works from `--prompt`.

## Still missing (and why)

| Gap | Why it is not done |
| --- | --- |
| Terminal graphics (sixel/kitty/iTerm) | Needs a graphics layer `tui` deliberately does not have; the transcript row names the file instead. |
| Clipboard paste | A clipboard dependency for one gesture when `@file` already works. |
| MCP image blocks | `crates/mcp/src/convert.rs` still flattens `image` blocks to `[image image/png 12kB]`. Retiring that needs `ToolOutcome { text, images }` in `execute_tool`, the cleaner v2 of the read_image hop. |
| Vision capability detection | `/models` exposes modalities on some providers and nothing on most. The harness attempts the request and lets the provider's error surface. |
| Image dimensions | No decoder dependency, so `read_image` reports bytes and type only; the token estimate is conservative instead. |
| `/cost` for generations | `usage_events` stores tokens; a per-image count needs its own migration. |

## Traps

- **Never base64 into a tool result.** It is clipped at 32k head + 8k tail; the model
  gets a corrupt image and a huge bill.
- **Persist bytes at expansion time.** A resume replays rows, not `@` mentions; a moved
  source file must not take the picture with it.
- **`read_image` is a read, checked like `read_file`** — including symlink resolution.
  File tools are not sandboxed; the policy is the whole boundary.
- **The parts field is `skip`ped in the old derive's place.** Do not add a second
  serializer or the wire shape and the transcript will disagree.
- **`message_assets` has no FK on `(session_id, seq)`** on purpose: a rewind deletes
  message rows and must not cascade a link the same turn still references.
- **A test that needs the image config must not install it** (`configure_images` takes
  the first call only, like every other process-wide handle).
- **Test fixtures:** a 1×1 PNG as a byte constant, and the `Scratch` guard bound to a
  named local.
