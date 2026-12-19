//! `semantic_search`: the model's half of the optional embedding index.
//!
//! The three text search tools each own a store — `recall` the transcript FTS,
//! `note_search` the notes FTS, `memory_search` a substring scan — and all three
//! miss a paraphrase. This tool is the one call that does not need the right words.
//!
//! Two constraints shape it:
//!
//! - **It never degrades an FTS answer.** With no `[embedding]` section there is
//!   nothing stored, so it returns a sentence saying the layer is off and pointing at
//!   the FTS tool for the same corpus. Answering "no match" would be a lie the model
//!   cannot distinguish from an empty index.
//! - **It refuses rather than mixing models.** Vectors from two embedding models are
//!   not comparable, so a query embedded by model A can only be matched against
//!   vectors from A. `store::search_embeddings` filters on the source for exactly
//!   this reason, and the report says so when the corpus is empty because of it.
//!
//! The endpoint arrives through a process-wide handle like `configure_images`:
//! `execute_tool` takes no context, and this crate must not read
//! `~/.agents/credential/config.json` (that is `app`'s job).

use std::sync::OnceLock;
use std::time::Duration;

use store::{EmbeddingKind, EmbeddingSource, Store};

use super::*;

/// The embedding endpoint, installed once at startup by the binary.
///
/// `None` means semantic search is not configured, which is the default and not an
/// error: the tool stays offered so the model can learn that the layer is off rather
/// than silently falling back to a keyword search it did not ask for.
#[derive(Clone, Debug)]
pub struct SemanticConfig {
    /// Provider name, for the message. Never the key.
    pub provider: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    /// The `input_type` a query must carry, for an asymmetric endpoint such as
    /// NVIDIA's NIM embedding models. `None` leaves the field out entirely, which is
    /// what a symmetric model (OpenAI's) expects.
    pub input_type: Option<String>,
}

impl SemanticConfig {
    pub fn source(&self) -> EmbeddingSource {
        EmbeddingSource::new(&self.base_url, &self.model)
    }
}

static CONFIG: OnceLock<Option<SemanticConfig>> = OnceLock::new();

/// Installs the embedding endpoint. The first call wins, so one test cannot redirect
/// another mid-run — the same rule every other process-wide handle has.
pub fn configure_semantic(config: Option<SemanticConfig>) {
    let _ = CONFIG.set(config);
}

/// The installed endpoint, if any.
pub fn semantic_config() -> Option<&'static SemanticConfig> {
    CONFIG.get().and_then(|config| config.as_ref())
}

/// How long one embedding request may take. A turn must not hang forever on a
/// provider that never answers.
const EMBED_TIMEOUT: Duration = Duration::from_secs(60);

/// The most text one message contributes to its vector.
///
/// A tool result can be 40k characters; the vector is meant to describe the *subject*
/// of a row, and the opening few thousand characters name it. Sending the whole thing
/// costs tokens for no gain in ranking.
const MAX_EMBED_CHARS: usize = 8_000;

#[derive(serde::Serialize)]
struct EmbeddingRequest<'a> {
    model: &'a str,
    input: &'a [String],
    /// Present only for an asymmetric endpoint; a symmetric model rejects a field it
    /// does not define, so the key is omitted rather than sent as `null`.
    #[serde(skip_serializing_if = "Option::is_none")]
    input_type: Option<&'a str>,
}

#[derive(serde::Deserialize)]
struct EmbeddingResponse {
    #[serde(default)]
    data: Vec<EmbeddingDatum>,
}

#[derive(serde::Deserialize)]
struct EmbeddingDatum {
    #[serde(default)]
    index: usize,
    embedding: Vec<f32>,
}

/// One embedding for one string, synchronously.
///
/// Blocking because `execute_tool` is: it runs inside `spawn_blocking`, so a
/// `reqwest::blocking` call is the right shape and an async one would need a runtime
/// this crate deliberately does not depend on.
fn embed_one(config: &SemanticConfig, text: &str) -> Result<Vec<f32>, String> {
    let url = format!("{}/embeddings", config.base_url.trim_end_matches('/'));
    let body = EmbeddingRequest {
        model: &config.model,
        input: &[text.to_string()],
        input_type: config.input_type.as_deref(),
    };
    let client = reqwest::blocking::Client::builder()
        .user_agent("my-rust-harness/0.1.0")
        .timeout(EMBED_TIMEOUT)
        .build()
        .map_err(|error| format!("semantic_search: failed to build client: {}", error))?;
    let response = client
        .post(&url)
        .bearer_auth(&config.api_key)
        .json(&body)
        .send()
        .map_err(|error| format!("semantic_search: {}: {}", url, error))?;
    let status = response.status();
    let body = response
        .text()
        .map_err(|error| format!("semantic_search: read body: {}", error))?;
    if !status.is_success() {
        // The provider's own message is the only thing that explains a 400 from an
        // embedding endpoint, so it is quoted (clipped) rather than replaced.
        let detail: String = body.chars().take(600).collect();
        return Err(format!(
            "semantic_search: HTTP {} from {}: {}",
            status, url, detail
        ));
    }
    let parsed: EmbeddingResponse = serde_json::from_str(&body)
        .map_err(|error| format!("semantic_search: unexpected response shape: {}", error))?;
    let datum = parsed
        .data
        .into_iter()
        .next()
        .ok_or_else(|| "semantic_search: the provider returned no embedding".to_string())?;
    let _ = datum.index;
    if datum.embedding.is_empty() {
        return Err("semantic_search: the provider returned an empty embedding".to_string());
    }
    Ok(datum.embedding)
}

/// Which corpus to search, judged from the `kind` argument.
fn kind_from(name: Option<&str>) -> Result<EmbeddingKind, String> {
    match name.map(str::trim).filter(|name| !name.is_empty()) {
        None => Ok(EmbeddingKind::Message),
        Some(name) => EmbeddingKind::parse(name).ok_or_else(|| {
            format!("semantic_search: 'kind' must be 'message', 'note', or 'memory', got '{name}'")
        }),
    }
}

/// `semantic_search`: embed the query, rank the stored vectors, resolve the hits.
///
/// The excerpt each hit prints is read from the row's own table, never from the
/// vector: the vector is a number, and a model that got only ids could not act on the
/// answer.
pub(super) fn semantic_search(
    query: &str,
    limit: usize,
    kind: Option<&str>,
) -> Result<String, String> {
    let kind = kind_from(kind)?;
    let query = query.trim();
    if query.is_empty() {
        return Err("semantic_search: 'query' is empty".to_string());
    }
    let Some(config) = semantic_config() else {
        return Err(format!(
            "semantic_search: no embedding provider is configured, so the semantic layer is \
			 off. Add an `[embedding]` section (`provider` and `model`) to \
			 .agents/config.toml and run /embed — the keyword tools still work without it: {}.",
            fts_hint(kind)
        ));
    };
    let store = knowledge_store()?;
    let (total, stale) = store
        .embedding_stats(kind)
        .map_err(|error| format!("semantic_search: {error}"))?;
    if total == 0 {
        return Err(format!(
            "semantic_search: no {} vectors are stored yet, so nothing can be compared. \
			 Run /embed {} first. The keyword tool still works in the meantime: {}.",
            kind.as_str(),
            kind.as_str(),
            fts_hint(kind)
        ));
    }
    // An embed is a network call, so it happens after the cheap checks above: a
    // corpus that does not exist is not worth a request.
    let vector = embed_one(config, &queried_text(query))?;
    let hits = store
        .search_embeddings(kind, &config.source(), &vector, limit)
        .map_err(|error| format!("semantic_search: {error}"))?;
    if hits.is_empty() {
        let mut text = format!(
            "No semantic match for '{query}' in {} ({total} vector(s) stored",
            kind.as_str()
        );
        if stale > 0 {
            text.push_str(&format!(
                ", {stale} stale — their text changed since they were embedded, so they were \
				 skipped rather than compared against a vector they no longer describe; run \
				 /embed to refresh them"
            ));
        }
        text.push_str(").");
        // A corpus built by another model is the one cause nothing else explains, so it
        // is named rather than left as an empty result.
        if let Some(other) = other_source(&store, kind, config) {
            text.push_str(&format!(
                " The stored vectors come from {other}, not {}, so they are not comparable \
				 with this query's embedding. Run /embed {} --rebuild to replace them.",
                config.model,
                kind.as_str()
            ));
        }
        return Ok(text);
    }

    let mut out = format!(
        "{} semantic match(es) for '{query}' in {} (by similarity, not keywords):\n",
        hits.len(),
        kind.as_str()
    );
    for hit in &hits {
        out.push_str(&format!("\n--- similarity {:.3}\n", hit.score));
        match resolve_hit(&store, kind, &hit.row_id) {
            Some(text) => out.push_str(&text),
            // The row is gone but its vector was not (a delete that missed the cascade).
            // Saying so beats printing an id the model cannot look up.
            None => out.push_str("[row no longer exists; run /embed to clean the index]\n"),
        }
    }
    Ok(out)
}

/// The text a query is embedded as — trimmed and bounded the same way an indexed row
/// is, so a query and a row that say the same thing produce comparable vectors.
fn queried_text(query: &str) -> String {
    let trimmed = query.trim();
    if trimmed.chars().count() <= MAX_EMBED_CHARS {
        return trimmed.to_string();
    }
    trimmed.chars().take(MAX_EMBED_CHARS).collect()
}

/// The keyword tool that covers the same corpus, so a refusal is actionable.
fn fts_hint(kind: EmbeddingKind) -> &'static str {
    match kind {
        EmbeddingKind::Message => "`recall` for the transcript",
        EmbeddingKind::Note => "`note_search` for notes",
        EmbeddingKind::Memory => "`memory_search` for curated memory",
    }
}

/// Another model's source in the corpus, if any, so an empty result can explain
/// itself.
fn other_source(store: &Store, kind: EmbeddingKind, config: &SemanticConfig) -> Option<String> {
    let mine = config.source();
    store
        .stored_embeddings(kind)
        .ok()?
        .into_iter()
        .map(|stored| stored.source)
        .find(|source| source != mine.as_str())
}

/// The excerpt for one hit, read from the row's own table.
fn resolve_hit(store: &Store, kind: EmbeddingKind, row_id: &str) -> Option<String> {
    match kind {
        EmbeddingKind::Message => message_excerpt(store, row_id),
        EmbeddingKind::Note => note_excerpt(store, row_id),
        // Memory is files, not rows, so `embedding_row_text` cannot resolve it. The id
        // is the file stem and `MemoryStore` is the only thing that can find the
        // entry — searched by id prefix, which `find` already accepts from either end
        // because the printed handle is the tail.
        EmbeddingKind::Memory => memory_excerpt(row_id),
    }
}

fn memory_excerpt(row_id: &str) -> Option<String> {
    let memory = memory_store().find(row_id).ok().flatten()?;
    Some(format!(
        "- {} [{}] {}: {}\n      {}\n",
        store::short_id(&memory.id),
        memory.scope,
        memory.kind,
        clip_chars(&memory.body, 600),
        memory.path
    ))
}

fn message_excerpt(store: &Store, row_id: &str) -> Option<String> {
    store
        .embedding_row_text(EmbeddingKind::Message, row_id)
        .map(|row| {
            format!(
                "session {} | {} | seq {} | {}\n{}\n",
                short_session(&row.session_id),
                if row.title.is_empty() {
                    "untitled"
                } else {
                    &row.title
                },
                row.seq,
                row.created_at,
                clip_chars(&row.text, 320)
            )
        })
}

fn note_excerpt(store: &Store, row_id: &str) -> Option<String> {
    store
        .embedding_row_text(EmbeddingKind::Note, row_id)
        .map(|row| {
            format!(
                "- {} [{}]{}: {}\n",
                short_session(row_id),
                row.kind,
                if row.subject.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", row.subject)
                },
                clip_chars(&row.text, 600)
            )
        })
}

/// A one-line clip, marking the cut.
fn clip_chars(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let head: String = flat.chars().take(max).collect();
    format!("{}… ({} chars)", head, flat.chars().count())
}
