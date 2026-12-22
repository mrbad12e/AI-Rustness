//! Tests for the semantic-search layer that need no network.
//!
//! The HTTP half is exercised by hand against a real endpoint; what is pinned here is
//! everything that decides *what* gets sent and *what* a report says, which is where
//! the expensive mistakes are — a vector paired with the wrong text, a corpus that
//! never becomes current, a silently mixed model.

use crate::project::EmbeddingSetting;
use crate::semantic;
use std::collections::HashMap;

fn providers(base_url: &str, key: &str) -> crate::config::AgentsConfig {
    let mut table = HashMap::new();
    table.insert(
        "local".to_string(),
        crate::config::ProviderConfig {
            provider_type: "openai".to_string(),
            key: key.to_string(),
            base_url: base_url.to_string(),
        },
    );
    table
}

fn setting() -> EmbeddingSetting {
    EmbeddingSetting {
        provider: "local".to_string(),
        model: "embed-small".to_string(),
        input_type: None,
    }
}

#[test]
fn a_configured_provider_becomes_an_endpoint_without_exposing_the_key() {
    let config = semantic::config_from(
        &setting(),
        &providers("http://localhost:1234/v1", "sk-secret"),
    )
    .expect("a usable config");
    assert_eq!(config.model, "embed-small");
    // The description is printed to the transcript, so the key must never be in it.
    let described = config.describe();
    assert!(described.contains("embed-small"), "{described}");
    assert!(described.contains("local"), "{described}");
    assert!(!described.contains("sk-secret"), "{described}");
}

#[test]
fn a_missing_provider_or_model_is_a_sentence_not_a_silent_default() {
    let error = semantic::config_from(&setting(), &HashMap::new())
        .unwrap_err()
        .to_string();
    assert!(error.contains("local"), "{error}");
    assert!(error.contains("unavailable"), "{error}");

    // A provider with no key would 401 at the first request; saying so now is the
    // difference between a config fix and a debugging session.
    let error = semantic::config_from(&setting(), &providers("http://localhost/v1", "  "))
        .unwrap_err()
        .to_string();
    assert!(error.contains("no API key"), "{error}");

    // A model name is required: a guessed one is a 404 that reads as "provider down".
    let mut blank = setting();
    blank.model = "  ".to_string();
    let error = semantic::config_from(&blank, &providers("http://localhost/v1", "k"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("no model"), "{error}");
}

#[test]
fn the_embedded_text_is_trimmed_bounded_and_stable() {
    // Whitespace-only text has nothing to embed and must not become a vector.
    assert_eq!(semantic::embeddable_text("   \n\t "), None);
    assert_eq!(
        semantic::embeddable_text("a fact"),
        Some("a fact".to_string())
    );

    // A long message is cut, not refused: the vector describes the subject of a row
    // and the first few thousand characters name it.
    let long = "x".repeat(semantic::MAX_EMBED_CHARS + 100);
    let text = semantic::embeddable_text(&long).expect("bounded, not refused");
    assert_eq!(text.chars().count(), semantic::MAX_EMBED_CHARS);

    // Stable: the hash of this text is the whole freshness check, so two calls with
    // the same row must produce the same string or the index never becomes current.
    assert_eq!(
        semantic::embeddable_text("a fact"),
        semantic::embeddable_text("a fact")
    );
}

#[test]
fn the_source_of_a_vector_covers_the_endpoint_as_well_as_the_model() {
    // Stored as `<base_url>|<model>` because the same model served by two endpoints is
    // not guaranteed to be the same weights, and two vector spaces are not comparable.
    let config = semantic::config_from(&setting(), &providers("http://localhost/v1/", "k"))
        .expect("a usable config");
    let source = store::EmbeddingSource::new(&config.base_url, &config.model);
    assert_eq!(source.as_str(), "http://localhost/v1|embed-small");
    // The trailing slash is trimmed, so one endpoint spelled two ways cannot split a
    // corpus in two.
    assert_eq!(
        source.as_str(),
        store::EmbeddingSource::new("http://localhost/v1", "embed-small").as_str()
    );
}

#[test]
fn a_report_states_what_was_embedded_and_what_was_left() {
    let report = semantic::IndexReport {
        kind: store::EmbeddingKind::Note,
        embedded: 8,
        skipped: 2,
        deferred: 40,
        model: "embed-small".to_string(),
    };
    let text = report.describe();
    assert!(text.contains("Embedded 8 of 50 notes"), "{text}");
    assert!(text.contains("already current"), "{text}");
    // The cap has to be visible, or a first pass over a large database looks broken
    // rather than bounded.
    assert!(text.contains("next run"), "{text}");
    assert!(
        text.contains(&semantic::MAX_TEXTS_PER_RUN.to_string()),
        "{text}"
    );
}

#[test]
fn the_status_report_names_the_two_failures_a_single_count_hides() {
    use store::Store;
    let dir = std::env::temp_dir().join(format!("my-rust-harness-semantic-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(dir.join("h.db")).unwrap();
    let lines = semantic::status_lines(&store, None);
    let joined = lines.join("\n");
    // Nothing configured is the default and must read as a fact, not an error.
    assert!(joined.contains("not configured"), "{joined}");
    assert!(joined.contains("keep working"), "{joined}");
    // Per kind, so "never indexed" and "all stale" are distinguishable.
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("no vectors stored"))
            .count(),
        3
    );
}

#[test]
fn the_default_kinds_are_the_cheap_ones() {
    // A bare `/embed` must not start with the transcript: notes and memory are tens of
    // rows, a transcript is thousands and is billed per token.
    assert_eq!(
        semantic::DEFAULT_KINDS,
        [store::EmbeddingKind::Note, store::EmbeddingKind::Memory]
    );
    assert!(!semantic::DEFAULT_KINDS.contains(&store::EmbeddingKind::Message));
}

#[test]
fn every_kind_has_a_stable_storage_spelling() {
    // The spelling is the `row_kind` CHECK constraint in migration 014, so renaming one
    // is a migration rather than a refactor.
    assert_eq!(store::EmbeddingKind::Message.as_str(), "message");
    assert_eq!(store::EmbeddingKind::Note.as_str(), "note");
    assert_eq!(store::EmbeddingKind::Memory.as_str(), "memory");
    for kind in store::EmbeddingKind::ALL {
        assert_eq!(store::EmbeddingKind::parse(kind.as_str()), Some(kind));
    }
    assert_eq!(store::EmbeddingKind::parse("nonsense"), None);
}

#[test]
fn an_embedding_config_is_built_without_a_home_directory() {
    // `config_from` takes the provider table rather than reading `$HOME`, which is what
    // lets this test and `/doctor` agree without a fixture.
    let config = semantic::config_from(&setting(), &providers("http://localhost/v1", "k")).unwrap();
    assert_eq!(config.provider, "local");
    assert_eq!(config.api_key, "k");
    // Absent `input_type` is the symmetric-model default, not an error: OpenAI's
    // endpoint rejects a field it does not define.
    assert_eq!(config.input_type, None);
}

#[test]
fn an_asymmetric_endpoint_gets_the_side_of_the_request_it_asked_for() {
    // NVIDIA's NIM embedding models reject a request that omits `input_type`
    // ("'input_type' parameter is required for asymmetric models"), while OpenAI's
    // `text-embedding-3-*` reject the field itself. One optional key, three
    // behaviours, and the document/query split is what makes `auto` correct: an
    // indexed row is a `passage`, a search is a `query`.
    let mut config =
        semantic::config_from(&setting(), &providers("http://localhost/v1", "k")).unwrap();
    let texts = vec!["a fact".to_string()];
    let body = |config: &semantic::EmbeddingConfig, query: bool| {
        serde_json::to_value(semantic::EmbeddingRequest::new(config, &texts, query)).unwrap()
    };

    // No configured side: the key is absent, not null.
    let plain = body(&config, false);
    assert!(plain.get("input_type").is_none(), "{plain}");

    config.input_type = Some(crate::project::EmbeddingInputType::Auto);
    assert_eq!(body(&config, false)["input_type"], "passage");
    assert_eq!(body(&config, true)["input_type"], "query");

    // A model that only accepts one side can be pinned to it.
    config.input_type = Some(crate::project::EmbeddingInputType::Query);
    assert_eq!(body(&config, false)["input_type"], "query");
    assert_eq!(body(&config, true)["input_type"], "query");

    config.input_type = Some(crate::project::EmbeddingInputType::Passage);
    assert_eq!(body(&config, false)["input_type"], "passage");
    assert_eq!(body(&config, true)["input_type"], "passage");
}

// ---- the vector-to-text pairing ----
//
// This is where a mistake is *undetectable* afterwards: a vector attached to the wrong
// row is a plausible-looking score for text nobody searched for, and nothing downstream
// can notice. So it is pinned here rather than only by hand against a real endpoint.

fn datum(index: usize, value: f32) -> semantic::EmbeddingDatum {
    semantic::EmbeddingDatum {
        index,
        embedding: vec![value, value + 1.0],
    }
}

#[test]
fn a_shuffled_batch_is_reordered_by_index() {
    // The API contract says to sort by `index`; a provider that returns them in another
    // order is the one case where the pairing can be repaired rather than guessed.
    let out = semantic::align_embeddings(vec![datum(2, 2.0), datum(0, 0.0), datum(1, 1.0)], 3)
        .expect("a full batch");
    assert_eq!(out[0], vec![0.0, 1.0]);
    assert_eq!(out[1], vec![1.0, 2.0]);
    assert_eq!(out[2], vec![2.0, 3.0]);
}

#[test]
fn a_response_without_index_information_keeps_the_arrival_order() {
    // Every index is 0, which is what a provider that does not implement the field
    // sends. Order is then the only correlation there is, and the small batch is what
    // makes it trustworthy — inventing an interpretation would be worse.
    let out =
        semantic::align_embeddings(vec![datum(0, 0.0), datum(0, 1.0)], 2).expect("a full batch");
    assert_eq!(out[0], vec![0.0, 1.0]);
    assert_eq!(out[1], vec![1.0, 2.0]);
}

#[test]
fn a_count_mismatch_is_refused_rather_than_truncated() {
    // Keeping the first n would leave the remaining rows looking indexed while holding
    // no vector, and `embedding_stats` would then report them as current.
    let error = semantic::align_embeddings(vec![datum(0, 0.0)], 3)
        .unwrap_err()
        .to_string();
    assert!(error.contains("1 embeddings for 3 inputs"), "{error}");
    assert!(error.contains("refusing to guess"), "{error}");

    // More answers than inputs is equally unusable: there is no text for the extra one.
    let error = semantic::align_embeddings(vec![datum(0, 0.0), datum(1, 1.0)], 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("2 embeddings for 1"), "{error}");
}

#[test]
fn an_empty_batch_is_not_an_error_and_an_empty_embedding_is() {
    // A kind with nothing stale must not fail the run.
    assert_eq!(
        semantic::align_embeddings(Vec::new(), 0).unwrap(),
        Vec::<Vec<f32>>::new()
    );
    // A zero-width vector has no direction, so it can never rank; storing it would
    // only make the row look indexed.
    let error = semantic::align_embeddings(
        vec![semantic::EmbeddingDatum {
            index: 0,
            embedding: Vec::new(),
        }],
        1,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("empty embedding"), "{error}");
}
