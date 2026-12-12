use super::*;
use serde_json::json;

fn example() -> Guidance<'static> {
    Guidance {
        names: HashSet::from(["note_search", "note_add", "todo_add", "recall", "semantic_search"]),
        ready: vec!["note"],
        suggested: HashSet::new(),
    }
}

#[test]
fn guidance_follows_offers_and_does_not_accumulate_on_a_persona() {
    let mut g = example();
    let prompt = g.prompt(true);
    for word in ["scope:\"run\"", "note_search", "note_add", "todo_add", "semantic_search"] {
        assert!(prompt.contains(word));
    }
    assert!(!prompt.contains("read_file") && !prompt.contains("background_exec"));
    g.ready.clear();
    let extra = g.prompt(false);
    assert!(extra.contains("recall") && !extra.contains("semantic_search"));
    let mut history = vec![ChatMessage::new(Role::SYSTEM, "persona")];
    for _ in 0..2 {
        with_prompt(&mut history, &extra, |h| {
            assert_eq!(h[0].content.as_ref().unwrap(), &format!("persona{extra}"));
        });
        assert_eq!(history[0].content.as_deref(), Some("persona"));
    }
}

#[test]
fn hints_are_scoped_to_corpus_and_turn() {
    let miss = Ok("No note matches 'q'");
    let mut g = example();
    assert!(g.hint("note_search", &json!({"scope":"run"}), miss).is_none());
    assert!(g.hint("recall", &Value::Null, Ok("No stored message matches 'q'")).is_none());
    assert!(g.hint("note_search", &Value::Null, miss).unwrap().contains("kind:\"note\""));
    assert!(g.hint("note_search", &Value::Null, miss).is_none());
    let mut other = example();
    assert!(other.hint("note_search", &Value::Null, miss).is_some());
    let mut tried = example();
    tried.hint("semantic_search", &json!({"kind":"note"}), Ok("results"));
    assert!(tried.hint("note_search", &Value::Null, miss).is_none());
}
