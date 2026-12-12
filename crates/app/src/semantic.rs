//! Semantic search: embeddings for transcripts, notes and memory.
//!
//! BM25 (`recall`, `note_search`) and the memory substring scan find words. They
//! cannot find a paraphrase, and no amount of tuning fixes that — "the shell is
//! confined" and "bash cannot write outside the project" share almost no terms.
//! This module is the optional layer that can, and it is *optional* in the strong
//! sense: with no `[embedding]` section in `.agents/config.toml` none of it runs,
//! nothing is stored, and every existing search answers exactly as before.
//!
//! ## Why the request lives here and the storage in `store`
//!
//! `store` has no HTTP and no `tokio`, deliberately — that is what lets the whole
//! test suite and every knowledge tool run offline. So the split is: this module
//! talks to an endpoint and hands vectors to `store::embeddings`, which owns the
//! schema, the staleness rules and the cosine comparison. A second copy of the
//! ranking arithmetic in here is how the two would eventually disagree.
//!
//! ## What is embedded
//!
//! The *body* of a row, never the whole record: a message's `reasoning_content` and
//! a note's `hits` counter are either enormous or irrelevant, and the embedded text
//! has to be stable or every search would invalidate the index it just used.
//!
//! ## Configuration
//!
//! ```toml
//! [embedding]
//! provider = "openai"        # a provider already in ~/.agents/credential/config.json
//! model = "text-embedding-3-small"
//! ```
//!
//! The key comes from `credential/config.json` by provider name, never from this
//! file, which is safe to commit — the same rule `[image]` follows.

use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::Client;
use store::{EmbeddingKind, EmbeddingSource, EmbeddingTarget, Store};

use crate::config;

/// How many texts one request carries.
///
/// Batch endpoints accept more, but every text is sent again on a retry, and the
/// whole batch is lost to one oversized member. A small batch keeps a failure cheap
/// to repeat without making a large corpus crawl.
pub const BATCH_SIZE: usize = 32;

/// The most texts one `/embed` run will send before stopping.
///
/// A first run over an existing database has thousands of rows, and embedding all of
/// them costs real money at a provider's per-token rate. The cap turns "run it" into
/// a bounded decision the user can repeat, rather than a bill they discover later.
pub const MAX_TEXTS_PER_RUN: usize = 512;

/// A text longer than this is cut before embedding.
///
/// Embedding models have their own token limits, and a tool result can be tens of
/// thousands of characters. Truncating is honest here in a way it is not for the
/// transcript: the vector describes the *subject* of a row, and the first 8k
/// characters name it. The footer says so on every report.
pub const MAX_EMBED_CHARS: usize = 8_000;

/// How long one embedding request may take.
const EMBED_TIMEOUT: Duration = Duration::from_secs(60);

/// The installed embedding endpoint, or `None` when none is configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingConfig {
    /// Provider name, for the report: the key itself is never printed.
    pub provider: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    /// `None` means the request carries no `input_type`, which is what a symmetric
    /// model (OpenAI's) expects. An asymmetric endpoint (NVIDIA NIM) rejects that
    /// with a 400, so its `[embedding]` section sets `input_type = "auto"`.
    pub input_type: Option<crate::project::EmbeddingInputType>,
}

impl EmbeddingConfig {
    fn source(&self) -> EmbeddingSource {
        EmbeddingSource::new(&self.base_url, &self.model)
    }

    /// A one-line description that never includes the key.
    pub fn describe(&self) -> String {
        format!("{} via {} ({})", self.model, self.provider, self.base_url)
    }
}

/// Builds the configuration from the project config plus the provider table.
///
/// Split from the caller so `/doctor` can report the *reason* a semantic search is
/// unavailable instead of a bare "not configured", and so no test needs `$HOME`.
pub fn config_from(setting: &crate::project::EmbeddingSetting, providers: &config::AgentsConfig) -> Result<EmbeddingConfig> {
    let Some(provider) = providers.get(&setting.provider) else {
        anyhow::bail!(
            "no provider named '{}' in ~/.agents/credential/config.json; \
             semantic search is unavailable",
            setting.provider
        );
    };
    if provider.key.trim().is_empty() {
        anyhow::bail!(
            "provider '{}' has no API key in ~/.agents/credential/config.json",
            setting.provider
        );
    }
    if provider.base_url.trim().is_empty() {
        anyhow::bail!("provider '{}' has no base URL", setting.provider);
    }
    if setting.model.trim().is_empty() {
        anyhow::bail!("[embedding] names no model; add model = \"text-embedding-3-small\"");
    }
    Ok(EmbeddingConfig {
        provider: setting.provider.clone(),
        base_url: provider.base_url.clone(),
        api_key: provider.key.clone(),
        model: setting.model.clone(),
        input_type: setting.input_type,
    })
}

/// Reads the `[embedding]` section for `project` and installs it for the
/// `semantic_search` tool.
///
/// `Ok(None)` means the section is absent, which is the default and not an error:
/// the semantic layer is opt-in. `Err` means it is present but unusable (an unknown
/// provider, a missing key), which `/embed` reports rather than silently indexing
/// nothing. Installation is a process-wide `OnceLock`, so the first call decides —
/// a `--resume` later in the same process cannot repoint the tool at a different
/// model than the vectors were built with.
pub fn install(
    project: &std::path::Path,
    home: Option<&std::path::Path>,
) -> Result<Option<EmbeddingConfig>> {
    let loaded = crate::project::load(project, home);
    let Some(setting) = loaded.config.embedding.clone() else {
        return Ok(None);
    };
    let providers = crate::config::load_config()
        .map_err(|error| anyhow::anyhow!("could not read the provider config: {error}"))?;
    let config = config_from(&setting, &providers)?;
    tools::configure_semantic(Some(tools::SemanticConfig {
        provider: config.provider.clone(),
        base_url: config.base_url.clone(),
        api_key: config.api_key.clone(),
        model: config.model.clone(),
        // The tool only ever embeds a *query*, so it is given that side of the
        // choice: the document side belongs to `/embed`.
        input_type: config
            .input_type
            .map(|input_type| input_type.for_query().to_string()),
    }));
    Ok(Some(config))
}

/// The text one row is embedded as, or `None` when it has nothing worth embedding.
///
/// One place, so the index and a rebuild cannot disagree about what a row *is* — the
/// failure mode there is a corpus that never becomes current, because the text
/// computed for storage and the text computed for the hash are slightly different.
pub fn embeddable_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= MAX_EMBED_CHARS {
        return Some(trimmed.to_string());
    }
    Some(trimmed.chars().take(MAX_EMBED_CHARS).collect())
}

#[derive(serde::Serialize)]
struct EmbeddingRequest<'a> {
    model: &'a str,
    input: &'a [String],
    /// Omitted unless the `[embedding]` section asked for it, because a symmetric
    /// endpoint (OpenAI) rejects a field it does not define.
    #[serde(skip_serializing_if = "Option::is_none")]
    input_type: Option<&'a str>,
}

impl<'a> EmbeddingRequest<'a> {
    /// The body for one batch. `query` is true for a search query and false for a
    /// row being indexed; it only matters when the endpoint is asymmetric.
    fn new(config: &'a EmbeddingConfig, input: &'a [String], query: bool) -> Self {
        Self {
            model: &config.model,
            input,
            input_type: config.input_type.map(|input_type| {
                if query {
                    input_type.for_query()
                } else {
                    input_type.for_document()
                }
            }),
        }
    }
}

#[derive(serde::Deserialize)]
struct EmbeddingResponse {
    #[serde(default)]
    data: Vec<EmbeddingDatum>,
}

#[derive(serde::Deserialize)]
pub(crate) struct EmbeddingDatum {
    /// Some providers keep the input order, but the API contract says to sort by it:
    /// a batch of 32 that comes back shuffled would otherwise pair every vector with
    /// the wrong text, which is undetectable afterwards.
    #[serde(default)]
    pub(crate) index: usize,
    pub(crate) embedding: Vec<f32>,
}

/// Embeds `texts` in order, returning one vector per input.
///
/// Batched, because a provider charges per request as well as per token and a
/// one-at-a-time pass over a few hundred rows takes minutes. The caller supplies the
/// client so `/embed` and a test use the same code path. `query` says which side of
/// an asymmetric model this text belongs to (`semantic_search` is a query, `/embed`
/// is a document).
pub async fn embed_texts(
    client: &Client,
    config: &EmbeddingConfig,
    texts: &[String],
    query: bool,
) -> Result<Vec<Vec<f32>>> {
    let mut out = Vec::with_capacity(texts.len());
    for batch in texts.chunks(BATCH_SIZE) {
        out.extend(embed_batch(client, config, batch, query).await?);
    }
    Ok(out)
}

async fn embed_batch(
    client: &Client,
    config: &EmbeddingConfig,
    texts: &[String],
    query: bool,
) -> Result<Vec<Vec<f32>>> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!("{}/embeddings", config.base_url.trim_end_matches('/'));
    let body = EmbeddingRequest::new(config, texts, query);
    let response = client
        .post(&url)
        .bearer_auth(&config.api_key)
        .timeout(EMBED_TIMEOUT)
        .json(&body)
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        // The provider's message is the only thing that explains a 400 from an
        // embedding endpoint (a wrong model name, an unsupported dimension), so it is
        // quoted rather than replaced.
        let detail: String = body.chars().take(600).collect();
        anyhow::bail!("embedding request failed: HTTP {status} from {url}: {detail}");
    }
    let parsed: EmbeddingResponse = serde_json::from_str(&body)
        .with_context(|| format!("reading the embedding response from {url}"))?;
    align_embeddings(parsed.data, texts.len())
}

/// Pairs the provider's vectors with the texts that produced them, or refuses.
///
/// Split out from the request because this is where a mistake is *undetectable*
/// afterwards: a vector attached to the wrong row is a plausible-looking score for
/// text nobody searched for, and nothing downstream can notice. Three rules:
///
/// - **A response that reports distinct indices is sorted by them.** A batch of 32
///   returned shuffled would otherwise pair every vector with the wrong text.
/// - **A response with no index information keeps the arrival order**, which the
///   batch contract makes meaningful. A single-vector response and an all-zero one
///   are both that case: they say nothing either way, so inventing an interpretation
///   would be worse than trusting the documented order.
/// - **A count mismatch is an error, not a truncation.** Silently keeping the first
///   *n* pairs would leave the remaining rows looking indexed while holding no
///   vector, and `embedding_stats` would report them as current.
pub(crate) fn align_embeddings(data: Vec<EmbeddingDatum>, expected: usize) -> Result<Vec<Vec<f32>>> {
    if data.is_empty() && expected == 0 {
        return Ok(Vec::new());
    }
    let mut data = data;
    if data.iter().any(|datum| datum.index != 0) {
        data.sort_by_key(|datum| datum.index);
    }
    if data.len() != expected {
        anyhow::bail!(
            "the provider returned {} embeddings for {} inputs; \
             refusing to guess which text belongs to which vector",
            data.len(),
            expected
        );
    }
    for datum in &data {
        if datum.embedding.is_empty() {
            anyhow::bail!("the provider returned an empty embedding");
        }
    }
    Ok(data.into_iter().map(|datum| datum.embedding).collect())
}

/// What one indexing pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexReport {
    pub kind: EmbeddingKind,
    /// Texts sent to the provider.
    pub embedded: usize,
    /// Rows already current, so nothing was sent.
    pub skipped: usize,
    /// Rows left over because [`MAX_TEXTS_PER_RUN`] was reached.
    pub deferred: usize,
    pub model: String,
}

impl IndexReport {
    /// One paragraph for the transcript, which is where a user sees this.
    pub fn describe(&self) -> String {
        let what = match self.kind {
            EmbeddingKind::Message => "transcript messages",
            EmbeddingKind::Note => "notes",
            EmbeddingKind::Memory => "memory entries",
        };
        let mut text = format!(
            "Embedded {} of {} {} with {}.",
            self.embedded,
            self.embedded + self.skipped + self.deferred,
            what,
            self.model
        );
        if self.skipped > 0 {
            text.push_str(&format!(" {} were already current.", self.skipped));
        }
        if self.deferred > 0 {
            text.push_str(&format!(
                " {} are left for the next run (the cap is {} per run, so a first \
                 pass over a large database is not one surprise bill).",
                self.deferred, MAX_TEXTS_PER_RUN
            ));
        }
        text
    }
}

/// The default per-run kind list, so a bare `/embed` is useful rather than a syntax
/// question: notes and memory are small and cheap, transcripts are not.
pub const DEFAULT_KINDS: [EmbeddingKind; 2] = [EmbeddingKind::Note, EmbeddingKind::Memory];

/// Embeds everything stale for one kind, up to [`MAX_TEXTS_PER_RUN`].
///
/// The store owns "which rows are stale"; this owns "ask the provider and write the
/// answers back". Memory is the exception that needs the filesystem: curated entries
/// are Markdown files, so their set comes from `MemoryStore` and only freshness is a
/// database question.
pub async fn index_kind(
    client: &Client,
    store: &Store,
    config: &EmbeddingConfig,
    kind: EmbeddingKind,
    memories: Option<&store::MemoryStore>,
) -> Result<IndexReport> {
    let source = config.source();
    let candidates = match kind {
        EmbeddingKind::Memory => {
            let entries = memories
                .ok_or_else(|| anyhow::anyhow!("memory indexing needs the memory roots"))?
                .all();
            store.missing_memory_embeddings(&entries, &source)?
        }
        _ => store.embedding_candidates(kind, &source, usize::MAX)?,
    };
    let mut report = IndexReport {
        kind,
        model: config.model.clone(),
        ..IndexReport::default()
    };
    if candidates.is_empty() {
        return Ok(report);
    }
    let take = candidates.len().min(MAX_TEXTS_PER_RUN);
    report.deferred = candidates.len() - take;
    let batch = &candidates[..take];
    let texts: Vec<String> = batch
        .iter()
        .filter_map(|candidate| embeddable_text(&candidate.text))
        .collect();
    if texts.is_empty() {
        // Every candidate was blank, which `embedding_candidates` filters already;
        // counting them as skipped keeps the arithmetic in `describe` honest.
        report.skipped = batch.len();
        return Ok(report);
    }
    let vectors = embed_texts(client, config, &texts, false).await?;
    for (candidate, values) in batch.iter().zip(vectors.iter()) {
        let target = EmbeddingTarget {
            kind,
            row_id: candidate.row_id.clone(),
            // The text that was actually sent, not the raw row text: the hash has to
            // describe what the vector is *of*, or the freshness check re-embeds the
            // same row forever.
            text: embeddable_text(&candidate.text).unwrap_or_default(),
        };
        store.put_embedding(&target, &source, values)?;
        report.embedded += 1;
    }
    // A candidate whose text was blank was counted in `batch` but never sent; the two
    // lists are the same length only because `filter_map` above dropped nothing (the
    // candidates already exclude empty text), so no adjustment is needed here.
    Ok(report)
}

/// Semantic search over one kind, ranked by cosine similarity.
///
/// Returns the hits the store ranked; resolving an id to an excerpt is the caller's
/// job, because a transcript excerpt and a memory entry are rendered differently.
pub async fn search(
    client: &Client,
    store: &Store,
    config: &EmbeddingConfig,
    kind: EmbeddingKind,
    query: &str,
    limit: usize,
) -> Result<Vec<store::VectorHit>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let Some(text) = embeddable_text(query) else {
        return Ok(Vec::new());
    };
    // A search query is the `query` side of an asymmetric model; the index holds
    // `passage` vectors.
    let mut vectors = embed_texts(client, config, std::slice::from_ref(&text), true).await?;
    let Some(query_vector) = vectors.pop() else {
        return Ok(Vec::new());
    };
    store.search_embeddings(kind, &config.source(), &query_vector, limit)
}

/// How much of the index is current, for `/doctor` and the report `/embed` prints.
///
/// A single "(n indexed)" number hides the two failures that matter — nothing was
/// ever indexed, and everything is stale — which have different fixes.
pub fn status_lines(store: &Store, config: Option<&EmbeddingConfig>) -> Vec<String> {
    let mut lines = Vec::new();
    match config {
        Some(config) => lines.push(format!("Semantic search: enabled, {}", config.describe())),
        None => lines.push(
            "Semantic search: not configured — add an [embedding] section to \
             .agents/config.toml (provider, model). The FTS and substring search \
             paths keep working without it."
                .to_string(),
        ),
    }
    for kind in EmbeddingKind::ALL {
        let what = match kind {
            EmbeddingKind::Message => "transcript",
            EmbeddingKind::Note => "notes",
            EmbeddingKind::Memory => "memory",
        };
        match store.embedding_stats(kind) {
            Ok((0, _)) => lines.push(format!("  {what}: no vectors stored")),
            Ok((total, 0)) => lines.push(format!("  {what}: {total} vector(s), all current")),
            Ok((total, stale)) => lines.push(format!(
                "  {what}: {total} vector(s), {stale} stale (their text changed since \
                 they were embedded; run /embed to refresh them)"
            )),
            Err(error) => lines.push(format!("  {what}: could not be read ({error})")),
        }
    }
    // Naming the source matters: a corpus built by another model is not comparable,
    // and every query would come back empty for a reason nothing else explains.
    let sources: Vec<String> = EmbeddingKind::ALL
        .iter()
        .flat_map(|kind| store.stored_embeddings(*kind).unwrap_or_default())
        .map(|stored| stored.source)
        .filter(|source| config.is_none_or(|config| *source != *config.source().as_str()))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if !sources.is_empty() {
        lines.push(format!(
            "  WARNING: some vectors come from another embedding model or endpoint ({}); \
             they are skipped rather than compared, because two models' vectors are not \
             comparable. Run `/embed all --rebuild` to replace them.",
            sources.join(", ")
        ));
    }
    lines
}

#[cfg(test)]
#[path = "../test/semantic/mod.rs"]
mod semantic_tests;