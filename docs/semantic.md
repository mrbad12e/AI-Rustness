# Semantic search

**Status: implemented.** An optional layer that finds a row by **meaning**
instead of by the words it happens to contain. It sits beside `recall`, `note_search` and `memory_search`
without replacing them, and with no `[embedding]` section in
`.agents/config.toml` it does nothing at all.

## TL;DR

| You want… | Use |
| --- | --- |
| To find a word you remember | `recall` / `note_search` / `memory_search` |
| To find a *fact* you remember but not the wording | `semantic_search`, or `/embed` first |
| To turn the layer on | `[embedding]` in `.agents/config.toml` |
| To know whether it is on, and how current | `/embed` |
| To index what is stale | `/embed notes memory` |
| To start over after changing models | `/embed all --rebuild` |

The one-sentence version:

> **The three FTS/substring tools match terms; this one matches vectors, so it
> finds a paraphrase — and it is off until you configure it, on purpose.**

## Why it is optional

An embedding index needs a network endpoint and is billed per token of input. The
existing search paths need neither: they are SQLite over rows already in the
database. So the default has to be "off", and the *shape* of "off" matters:

- no `[embedding]` section → `semantic_search` refuses with a sentence naming the
  keyword tool for the same corpus;
- an empty index → it says so and names `/embed`, rather than answering "no match";
- a corpus from another model → it says which, because that is the one cause
  nothing else explains.

A tool that returned an empty result in any of those cases would be
indistinguishable from a real search that found nothing, and the model would
conclude the fact is not stored.

## Configuration

```toml
[embedding]
provider = "openai"                     # a provider in ~/.agents/credential/config.json
model = "text-embedding-3-small"
```

The key is **not** here. It is read from `credential/config.json` by provider
name, which is the directory the sandbox masks — the same split `[image]` uses,
and the same reason: `.agents/config.toml` is safe to commit and diff.

A **symmetric** model such as OpenAI's takes the text alone. An **asymmetric**
one — NVIDIA's NIM embedding models are the common case — rejects the request
without an `input_type`, and the two sides mean different things: an indexed row
is a `passage`, a search is a `query`. Set `input_type = "auto"` and each request
gets the side it belongs to; `query` or `passage` pins one side for a model that
only accepts that. Leave it out for a model that has never heard of the field.

```toml
[embedding]
provider = "nvidia"
model = "nvidia/nemotron-3.5-embed-8b"  # exactly as the provider's /models lists it
input_type = "auto"
```

A malformed or unknown provider is a startup warning, not a refusal: a project
that got one key wrong must still be able to run a session.

## What is indexed

Three layers, one table:

| Kind | Where the text comes from | Embedded as |
| --- | --- | --- |
| `transcript` | nonblank user requests and assistant answers without tool calls | the content |
| `notes` | `notes.body` | `subject`, blank line, body |
| `memory` | `<project>/.agents/memory/*.md`, `~/.agents/memory/*.md`, and the read-only `/etc/my-harness/memory/*.md` | `subject`, `[kind]`, body |

The subject and kind are included for notes and memory because `note_search`
searches the body only and `memory_search` the subject plus body: a query naming
a path has to be able to reach an entry filed *under* it, and `gotcha`/`decision`
are words people search by that bodies rarely contain.

`embeddable_text` bounds each input at 8k characters. That is honest here in a
way truncating a transcript would not be: a vector describes the *subject* of a
row, and the opening few thousand characters name it. The alternative — refusing
long rows — would silently leave long answers out of the index.

Migration 015 applies the same message eligibility to new candidates and old
vectors, before counting, checking readiness or ranking. No immediate rebuild
is needed. A transcript rebuild removes the excluded vectors physically.
Raw tool results and intermediate calls remain in the transcript; use `recall`
for literal evidence such as a diagnostic that never reached the final answer.

`cargo test -p store transcript_top_three` compares the old and new top three
on an offline word-count fixture. For both “home mask” and “retry delay” the
answer moves from fourth to second; for “tracecode” the only relevant result
(a tool log) disappears, but literal recall still finds it. This checks the
tradeoff, not a provider's relevance or a universal score cutoff. The default
corpus and cosine ranking are unchanged.

## Freshness, and why it needs two columns

The schema (`014_embeddings.sql`) keeps `text_sha256` and `source` per row, and
the three states they can be in are all different:

| `text_sha256` | Meaning | Next step |
| --- | --- | --- |
| the hash of the current text | current | nothing |
| `NULL` | the text changed (a trigger wrote this) | re-embed |
| *no row at all* | never offered to the indexer | embed |

Conflating the last two is what makes a half-finished index look complete, so
`/embed` reports them separately. The trigger watches **only `body`**, not the
whole row: `bump_note_hits` updates every matched note on every search, and a
trigger watching the row would invalidate the vector of a note nobody edited — so
searching would destroy the index that just answered the search.

`source` is `<base_url>|<model>` rather than the model alone. Two embedding
models produce vectors that are not comparable; their dimensions may not even
match. The same model name served by two endpoints is not guaranteed to be the
same weights either. `search_embeddings` filters on the source, so a corpus built
by something else is *skipped* rather than mixed — and `/embed` says when that is
why a search came back empty.

## The comparison

There is no vector extension in the bundled SQLite (`sqlite-vec` is not in the
offline registry either), so similarity is a Rust-side cosine over rows joined
against the existing tables. At the size this database reaches — a few thousand
messages — that beats opening a table whose index has to be kept in step with a
corpus that grows one row per request.

`crates/store/src/vector.rs` is dependency-free on purpose: the arithmetic is one
dot product and a float round trip. Two details are load-bearing:

- **the vectors are not assumed normalised**, because a self-hosted endpoint whose
  output is not would be ranked by magnitude — a silently wrong order;
- **accumulation is in `f64`**, because a 1024-term sum in `f32` loses enough
  precision on near-identical vectors to move the score, which is exactly where
  the ranking is decided.

A truncated blob is refused rather than shortened (a cosine over the wrong prefix
is a plausible score for the wrong text), and a non-finite component is refused
at the write so it cannot poison a whole comparison pass.

## `/embed`

```
/embed                          # status: configured endpoint, per-kind freshness
/embed notes                    # index what is stale for notes
/embed notes memory             # cheap half first, always
/embed all                      # notes, memory, then the transcript
/embed transcript --rebuild     # drop this kind's vectors, then rebuild
/embed all --rebuild            # what a model change needs
```

`MAX_TEXTS_PER_RUN` (512) bounds one run, and the report says how many were left
so a first pass over a large database is a decision the user can repeat rather
than a bill they discover later.

The kind order is fixed by `EmbedKind::ALL` and not by what was typed: notes and
memory are tens of rows, the transcript is thousands billed per token, so
`/embed transcript notes memory` still does the cheap half first. The parser sorts
so both front ends inherit it; `repl::run_embed` re-derives from `ALL` anyway, and
that is not redundant — it also removes duplicates, and a repeated kind would be a
second bill for one corpus.

## What this does not do

- **It does not change the FTS paths.** `recall`, `note_search` and
  `memory_search` answer exactly as they did; nothing about them consults the
  index. Tuning a keyword search with a vector reranker is a different design.
- **It does not embed on write.** A turn that writes a message does not block on
  an embedding request. The index is filled by an explicit `/embed`, which is also
  what keeps a session with no endpoint from paying for one.
- **It does not search across the layers in one call.** One `kind` per request,
  because the three corpora are rendered differently and a merged ranking of a
  transcript row against a memory entry is not a comparison anyone asked for.
- **It does not chain into `recall`.** A keyword search that came back empty does
  not silently become a vector search: the model chooses, and the tool description
  says why it would want to.

## Where the code lives

- `crates/store/src/vector.rs` — encode/decode, cosine, the `MAX_DIMS` ceiling.
- `crates/store/src/embeddings.rs` — `row_kind` storage, staleness, candidates,
  ranking, and `embedding_row_text` to resolve a hit back to a row.
- `crates/store/src/migrations/014_embeddings.sql` — the table and the four
  triggers.
- `crates/app/src/semantic.rs` — the HTTP request, the batching, `index_kind`,
  `search`, `status_lines` and `install` (which hands the endpoint to `tools`).
- `crates/tools/src/semantic.rs` — the `semantic_search` tool and its refusals.
- `crates/commands` — `EmbedAction`/`EmbedKind` parsing.
- `crates/repl` — `run_embed`, shared by both front ends.

## Things that will bite you

- **A stale vector must never be a hit.** Its text is no longer what the vector
  was computed from, so the excerpt shown to the model would contradict the score
  that found it. `search_embeddings` filters `text_sha256 IS NOT NULL` and that
  filter is not an optimisation.
- **`put_embedding` hashes the text it was *given*, not the row.** The caller must
  pass the same string it sent to the provider, or the freshness check re-embeds
  the same row forever.
- **Memory has no trigger.** It is files, so `missing_memory_embeddings` compares
  the on-disk text's hash against the stored one. A hand-edit is picked up by that
  comparison and nothing else. Machine-wide (`system`) entries are indexed with the
  rest: a vector is a read, and indexing them never writes their source files. A
  change an administrator makes is picked up by the same hash comparison.
- **The `embeddings` triggers reference the table**, so a test that rolls the
  schema back has to drop them first (`crates/store/test/store/migrations.rs`).
- **Tests must not call `configure_semantic`**, exactly like `configure_images`:
  the `OnceLock` takes the first call, so one test's endpoint would silently apply
  to every later one.
