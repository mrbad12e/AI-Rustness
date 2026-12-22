use std::path::{Path, PathBuf};

use reqwest::Client;
use store::Store;

/// The embedding endpoint for this run, or `None` when semantic search is off.
///
/// Reads the project config plus the provider table and installs the result for the
/// `semantic_search` tool as a side effect, so `/embed` and the tool always agree
/// about which endpoint they are talking to — a mismatch there would fill the index
/// with vectors no query could ever match. `app` owns the installation because
/// `repl` does not depend on `tools` and the tool's process-wide handle belongs to
/// the crate that defines it.
pub fn embedding_config(store: &Store) -> Option<app::semantic::EmbeddingConfig> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match app::semantic::install(Path::new(&chat::launch_dir()), home.as_deref()) {
        Ok(config) => {
            let _ = store;
            config
        }
        Err(error) => {
            eprintln!("warning: {error:#}");
            None
        }
    }
}

/// The storage spelling of a `/embed` kind.
pub fn embedding_kind(kind: commands::EmbedKind) -> store::EmbeddingKind {
    match kind {
        commands::EmbedKind::Transcript => store::EmbeddingKind::Message,
        commands::EmbedKind::Notes => store::EmbeddingKind::Note,
        commands::EmbedKind::Memory => store::EmbeddingKind::Memory,
    }
}

/// Runs `/embed` and returns the lines to show, so the REPL and the TUI cannot
/// disagree about what indexing reports.
///
/// The kinds are processed in [`commands::EmbedKind::ALL`] order rather than the order
/// they were typed, so `all` finishes the cheap half (notes, memory) before the
/// transcript even when the user wrote `transcript notes memory`. A failing kind does
/// not stop the next: a transcript pass over a large database is far more likely to
/// hit a rate limit than the notes pass before it, and reporting four lines where the
/// first is an error is more useful than reporting one.
pub async fn run_embed(
    client: &Client,
    store: &mut Store,
    action: commands::EmbedAction,
) -> Vec<String> {
    let config = match embedding_config(store) {
        Some(config) => config,
        None => return app::semantic::status_lines(store, None),
    };
    let (kinds, rebuild) = match action {
        commands::EmbedAction::Status => {
            return app::semantic::status_lines(store, Some(&config));
        }
        commands::EmbedAction::Index { kinds, rebuild } => (kinds, rebuild),
    };
    if kinds.is_empty() {
        return vec![
            "Usage: /embed [notes|memory|transcript|all] [--rebuild] — a bare /embed shows \
             what is indexed and whether the layer is configured."
                .to_string(),
        ];
    }
    let mut lines = Vec::new();
    let ordered: Vec<commands::EmbedKind> = commands::EmbedKind::ALL
        .into_iter()
        .filter(|kind| kinds.contains(kind))
        .collect();
    let memories = store::MemoryStore::new(chat::launch_dir());
    for kind in ordered {
        let store_kind = embedding_kind(kind);
        if rebuild {
            match store.clear_embeddings(Some(store_kind)) {
                Ok(removed) => lines.push(format!(
                    "Dropped {removed} stored {} vector(s); they are being rebuilt now.",
                    kind.as_str()
                )),
                Err(error) => lines.push(format!(
                    "Could not drop the {} vectors: {}",
                    kind.as_str(),
                    error
                )),
            }
        }
        match app::semantic::index_kind(client, store, &config, store_kind, Some(&memories)).await {
            Ok(report) => lines.push(report.describe()),
            Err(error) => lines.push(format!("Could not index {}: {:#}", kind.as_str(), error)),
        }
    }
    if rebuild {
        lines.push(
            "Rebuild finished. Vectors from two models are not comparable, so a changed \
             embedding model needs `/embed all --rebuild` to refresh every corpus."
                .to_string(),
        );
    }
    lines
}
