//! Tests for `semantic_search` that need no network.
//!
//! The HTTP half is exercised by hand against a real endpoint. What is pinned here is
//! the refusal behaviour, which is the important half: the semantic layer is optional,
//! and a call made when it is off must say so and name the keyword tool that covers
//! the same corpus. An empty result would be a lie the model cannot distinguish from
//! "nothing matched".

use super::*;

fn query(q: &str) -> Result<String, String> {
    execute_tool("semantic_search", &serde_json::json!({ "query": q }))
}

#[test]
fn semantic_search_is_offered_with_instructions_the_model_can_follow() {
    let spec = tools()
        .iter()
        .find(|spec| spec.name == "semantic_search")
        .expect("semantic_search spec");
    assert!(spec.description.len() > 200, "needs a real description");
    // The distinction from the keyword tools is the whole point, so it has to be in
    // the text or the model will never choose this one.
    assert!(spec.description.contains("meaning"), "{}", spec.description);
    assert!(spec.description.contains("recall"), "{}", spec.description);
    // And the requirement has to be stated, or the model will read "the layer is off"
    // as a transient failure and retry.
    assert!(
        spec.description.contains("[embedding]"),
        "{}",
        spec.description
    );
}

#[test]
fn an_unconfigured_layer_says_so_and_names_the_keyword_tool() {
    // No `configure_semantic` call has happened in this process, so the tool must
    // refuse with a sentence rather than an empty result — and the sentence has to
    // name the tool that does work, or the model has nowhere to go next.
    let error = query("how is the shell confined").expect_err("the layer is off");
    assert!(error.contains("no embedding provider"), "{error}");
    assert!(error.contains("[embedding]"), "{error}");
    assert!(error.contains("recall"), "{error}");
    // A request is what costs money, so it must not have been attempted. Naming a
    // keyword tool is the evidence that the refusal happened before the network.
    assert!(error.contains("keyword"), "{error}");
}

#[test]
fn every_kind_names_its_own_keyword_tool() {
    // The hint is per corpus: sending a note question to `recall` searches the wrong
    // store and reads as "the fact is not recorded".
    for (kind, expected) in [
        ("message", "recall"),
        ("note", "note_search"),
        ("memory", "memory_search"),
    ] {
        let error = execute_tool(
            "semantic_search",
            &serde_json::json!({ "query": "anything", "kind": kind }),
        )
        .expect_err("the layer is off");
        assert!(error.contains(expected), "{kind}: {error}");
    }
    // The default corpus is the transcript, because that is the largest store and the
    // one a paraphrase question is usually about.
    let default = query("anything").expect_err("off");
    assert!(default.contains("recall"), "{default}");
}

#[test]
fn an_unknown_kind_is_refused_before_anything_else() {
    // A typo must be a correctable error, not a silent fallback to the transcript:
    // searching the wrong corpus and finding nothing looks like an answer.
    let error = execute_tool(
        "semantic_search",
        &serde_json::json!({ "query": "x", "kind": "notes" }),
    )
    .expect_err("'notes' is the /embed spelling, not this one");
    assert!(error.contains("'kind' must be"), "{error}");
    assert!(error.contains("message"), "{error}");
}

#[test]
fn an_empty_query_is_refused() {
    let error = execute_tool("semantic_search", &serde_json::json!({ "query": "   " }))
        .expect_err("an empty query cannot be embedded");
    assert!(error.contains("empty"), "{error}");
}

#[test]
fn a_missing_query_argument_names_the_tool() {
    let error =
        execute_tool("semantic_search", &serde_json::json!({})).expect_err("query is required");
    assert!(error.contains("semantic_search"), "{error}");
    assert!(error.contains("missing 'query'"), "{error}");
}

#[test]
fn the_tool_is_shared_across_every_subagent_lane() {
    // A sub-agent that could not search by meaning would re-derive what the leader
    // already recorded, which is the failure the notes bus exists to prevent.
    let available: Vec<&str> = tools().iter().map(|spec| spec.name.as_ref()).collect();
    for scope in [SubagentScope::All, SubagentScope::Repo, SubagentScope::Web] {
        let kept = subagent_tools_scoped(&available, scope);
        assert!(kept.contains(&"semantic_search"), "{:?} dropped it", scope);
    }
}
