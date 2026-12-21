use super::*;
use serde_json::json;

fn example() -> Guidance<'static> {
    Guidance {
        names: HashSet::from([
            "note_search",
            "note_add",
            "todo_add",
            "recall",
            "semantic_search",
        ]),
        ready: vec!["note"],
        suggested: HashSet::new(),
        repeats: Repeats::default(),
    }
}

#[test]
fn guidance_follows_offers_and_does_not_accumulate_on_a_persona() {
    let mut g = example();
    let prompt = g.prompt(true);
    for word in [
        "scope:\"run\"",
        "note_search",
        "note_add",
        "todo_add",
        "semantic_search",
    ] {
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
    assert!(
        g.hint("note_search", &json!({"scope":"run"}), miss)
            .is_none()
    );
    assert!(
        g.hint("recall", &Value::Null, Ok("No stored message matches 'q'"))
            .is_none()
    );
    assert!(
        g.hint("note_search", &Value::Null, miss)
            .unwrap()
            .contains("kind:\"note\"")
    );
    assert!(g.hint("note_search", &Value::Null, miss).is_none());
    let mut other = example();
    assert!(other.hint("note_search", &Value::Null, miss).is_some());
    let mut tried = example();
    tried.hint("semantic_search", &json!({"kind":"note"}), Ok("results"));
    assert!(tried.hint("note_search", &Value::Null, miss).is_none());
}

#[test]
fn repeated_misses_require_a_streak_and_stay_in_scope() {
    let mut parent = example();
    let mut child = example();
    let args = json!({"scope":"run", "query":"cache key"});
    let miss = Ok("No note matches 'cache key'");
    let search = |g: &mut Guidance| g.hint("note_search", &args, miss);
    for interrupt in [Ok("found"), Err(&"failed".to_string())] {
        assert!(search(&mut parent).is_none());
        assert!(search(&mut parent).is_none());
        assert!(parent.hint("note_search", &args, interrupt).is_none());
    }
    assert!(search(&mut parent).is_none());
    assert!(
        parent
            .hint("note_search", &json!({"scope":"run","query":"other"}), miss)
            .is_none()
    );
    assert!(search(&mut parent).is_none());
    assert!(search(&mut parent).is_none());
    assert!(search(&mut child).is_none());
    let hint = search(&mut parent).unwrap();
    assert!(hint.contains("same scope") && !hint.contains("semantic_search"));
    assert!(search(&mut parent).is_none());
    assert!(search(&mut child).is_none());
    assert_eq!(search(&mut child), Some(hint));
}

#[test]
fn large_reads_require_identical_pages_and_an_available_range_tool() {
    let mut g = example();
    g.names.insert("read_file");
    let page = "x".repeat(16384);
    let path = json!({"path":"a"});
    for _ in 0..2 {
        assert!(g.hint("read_file", &path, Ok(&page)).is_none());
    }
    g.names.insert("read_lines");
    for _ in 0..2 {
        assert!(g.hint("read_file", &path, Ok("small")).is_none());
    }
    for start in [1, 101, 201] {
        assert!(
            g.hint("read_lines", &json!({"path":"a","start":start}), Ok(&page))
                .is_none()
        );
    }
    assert!(
        g.hint("read_file", &json!({"path":"b"}), Ok(&page))
            .is_none()
    );
    assert!(g.hint("read_file", &path, Ok(&page)).is_none());
    assert!(g.hint("read_file", &path, Err(&page)).is_none());
    assert!(g.hint("read_file", &path, Ok(&page)).is_none());
    let changed = format!("{page}!");
    assert!(g.hint("read_file", &path, Ok(&changed)).is_none());
    assert!(
        g.hint("read_file", &path, Ok(&changed))
            .unwrap()
            .contains("read_lines")
    );
    for _ in 0..2 {
        assert!(g.hint("read_lines", &path, Ok(&page)).is_none());
    }
}
