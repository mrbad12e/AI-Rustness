use super::*;

#[test]
fn answer_by_number_indexes_the_pending_options() {
    let api = DecisionApi::new();
    api.set_ui_owner(Some("sess".to_string()));
    let first = api
        .ask_owned(
            "first".to_string(),
            vec!["a".to_string(), "b".to_string()],
            "".to_string(),
            "sess",
            "label",
        )
        .unwrap();

    // `/decide 2` answers the newest question with its *second option*, not
    // the second question with its first option.
    let decided = api.answer_by_number(2).unwrap();
    assert_eq!(decided.id, first.id);
    assert_eq!(decided.answer, Some(1));

    // Nothing pending is a different message from an out-of-range number.
    let error = api.answer_by_number(1).unwrap_err().to_string();
    assert!(error.contains("nothing is pending"), "{error}");

    // Out of range still names the option count of the question it found.
    let second = api
        .ask_owned(
            "second".to_string(),
            vec!["c".to_string(), "d".to_string(), "e".to_string()],
            "".to_string(),
            "sess",
            "label",
        )
        .unwrap();
    let error = api.answer_by_number(4).unwrap_err().to_string();
    assert!(error.contains("3 option(s)"), "{error}");
    assert_eq!(api.newest_pending().unwrap().map(|d| d.id), Some(second.id));

    let decided = api.answer_by_number(3).unwrap();
    assert_eq!(decided.id, second.id);
    assert_eq!(decided.answer, Some(2));
}

#[test]
fn answer_text_stores_free_text_and_blocks_further_answers() {
    let store = MemoryDecisionStore::new();
    let decision = store
        .ask(NewDecision::new(
            "which color?".to_string(),
            vec!["red".to_string(), "blue".to_string()],
            "the banner".to_string(),
        ))
        .unwrap();

    let answered = store
        .answer_text(decision.id, "actually green".to_string())
        .unwrap();
    assert_eq!(answered.answer, None);
    assert_eq!(answered.answer_text.as_deref(), Some("actually green"));

    // A second answer is rejected: one answer per decision.
    assert!(store.answer(decision.id, 0).is_err());
    assert!(
        store
            .answer_text(decision.id, "still green".to_string())
            .is_err()
    );

    // Free text counts as answered: the decision no longer appears pending.
    assert!(store.pending().is_empty());
    let stats = store.stats();
    assert_eq!(stats.total, 1);
    assert_eq!(stats.pending, 0);
    assert_eq!(stats.answered, 1);

    let got = store.get(decision.id).unwrap();
    assert_eq!(got.answer_text.as_deref(), Some("actually green"));
}

#[test]
fn answer_text_is_rejected_when_empty_or_too_long() {
    let store = MemoryDecisionStore::new();
    let decision = store
        .ask(NewDecision::new(
            "which color?".to_string(),
            vec!["red".to_string(), "blue".to_string()],
            "".to_string(),
        ))
        .unwrap();

    assert!(store.answer_text(decision.id, "   ".to_string()).is_err());
    let long = "x".repeat(201);
    assert!(store.answer_text(decision.id, long).is_err());
    let ok = store
        .answer_text(decision.id, "  fine  ".to_string())
        .unwrap();
    assert_eq!(ok.answer_text.as_deref(), Some("fine"));
    assert!(store.pending().is_empty());
}

#[test]
fn decision_api_answer_with_text_notifies_listener() {
    let api = DecisionApi::new();
    let calls = Arc::new(Mutex::new(0usize));
    let counter = Arc::clone(&calls);
    api.set_listener(Some(Arc::new(move |_: DecisionSnapshot| {
        *counter.lock().unwrap() += 1;
    })));
    api.set_ui_owner(Some("sess".to_string()));
    let decision = api
        .ask(
            "which color?".to_string(),
            vec!["red".to_string(), "blue".to_string()],
            "".to_string(),
        )
        .unwrap();

    let id = decision.id;
    api.answer_with_text(id, "actually green".to_string())
        .unwrap();

    // Free text counts as answered: it drops out of the pending snapshot.
    let snapshot = api.snapshot();
    assert_eq!(snapshot.items.len(), 0);
    assert_eq!(snapshot.pending, 0);
    assert_eq!(snapshot.answered, 1);
    assert_eq!(*calls.lock().unwrap(), 2);

    let got = api.get(id).unwrap();
    assert_eq!(got.answer_text.as_deref(), Some("actually green"));
    assert_eq!(api.stats().pending, 0);
    assert_eq!(api.stats().answered, 1);
}

#[test]
fn ask_and_wait_answers_from_answer_with_text_before_timeout() {
    // Free text must break the `ask_and_wait` poll loop: store free text on
    // another thread before the timeout, and `ask_and_wait` must return
    // `Waited::Answered` instead of waiting out the deadline. A small timeout
    // (100 ms) makes a regression fail fast instead of hanging.
    let api = DecisionApi::new();
    api.set_responder(Some(Arc::new(AlwaysAnswersText)));
    let result = api.ask_and_wait(
        "pick one".to_string(),
        vec!["a".to_string(), "b".to_string()],
        "".to_string(),
        "sess",
        "label",
        Duration::from_millis(100),
    );
    let Waited::Answered { decision, index } = result else {
        panic!("expected Answered before the timeout, got {result:?}");
    };
    // Free text counts as answered; `index` is 0 for a text answer.
    assert_eq!(index, 0);
    assert_eq!(decision.answer, None);
    assert_eq!(decision.answer_text.as_deref(), Some("in my own words"));
}
