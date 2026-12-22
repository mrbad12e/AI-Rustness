use super::*;

#[test]
fn ask_and_wait_notifies_the_listener_once_per_ask() {
    let api = DecisionApi::new();
    let calls = Arc::new(Mutex::new(0usize));
    let counter = Arc::clone(&calls);
    api.set_listener(Some(Arc::new(move |_: DecisionSnapshot| {
        *counter.lock().unwrap() += 1;
    })));
    api.set_responder(Some(Arc::new(AlwaysAnswers)));

    let waited = api.ask_and_wait(
        "pick".to_string(),
        vec!["a".to_string(), "b".to_string()],
        "".to_string(),
        "",
        "",
        Duration::from_secs(5),
    );
    assert!(matches!(waited, Waited::Answered { index: 0, .. }));

    // One ask and one answer: two repaints, never a duplicate for the ask.
    // (An extra `emit()` in `ask_and_wait` made the panel paint the same
    // question twice.)
    assert_eq!(*calls.lock().unwrap(), 2);
}

// ---- multiple_ask ---------------------------------------------------------

#[test]
fn answer_many_records_sorted_indices_and_counts_as_answered() {
    let store = MemoryDecisionStore::new();
    let decision = store
        .ask(
            NewDecision::new(
                "which extras?".to_string(),
                vec!["a".to_string(), "b".to_string(), "c".to_string()],
                "".to_string(),
            )
            .multiple(),
        )
        .unwrap();
    assert!(decision.multiple);
    assert!(!decision.is_answered());

    // Out of order on purpose: the stored answer must read in option order.
    let answered = store.answer_many(decision.id, vec![2, 0]).unwrap();
    assert_eq!(answered.answers, vec![0, 2]);
    assert_eq!(answered.answer, None);
    assert!(answered.is_answered());
    assert_eq!(answered.answer_label().as_deref(), Some("a, c"));

    // The shared predicate is what pending/stats/decision_list now use.
    assert_eq!(store.stats().pending, 0);
    assert_eq!(store.stats().answered, 1);
    assert!(store.pending().is_empty());
}

#[test]
fn answer_many_refuses_empty_duplicate_out_of_range_and_already_answered() {
    let store = MemoryDecisionStore::new();
    let decision = store
        .ask(
            NewDecision::new(
                "which?".to_string(),
                vec!["a".to_string(), "b".to_string()],
                "".to_string(),
            )
            .multiple(),
        )
        .unwrap();

    let error = store
        .answer_many(decision.id, vec![])
        .unwrap_err()
        .to_string();
    assert!(error.contains("at least one"), "{error}");

    let error = store
        .answer_many(decision.id, vec![1, 1])
        .unwrap_err()
        .to_string();
    assert!(error.contains("twice"), "{error}");

    let error = store
        .answer_many(decision.id, vec![5])
        .unwrap_err()
        .to_string();
    assert!(error.contains("out of range"), "{error}");

    store.answer_many(decision.id, vec![0]).unwrap();
    let error = store
        .answer_many(decision.id, vec![1])
        .unwrap_err()
        .to_string();
    assert!(error.contains("already answered"), "{error}");
}

#[test]
fn single_select_store_refuses_a_set_and_lands_one_index_in_answer() {
    let store = MemoryDecisionStore::new();
    let decision = store
        .ask(NewDecision::new(
            "which?".to_string(),
            vec!["a".to_string(), "b".to_string()],
            "".to_string(),
        ))
        .unwrap();
    assert!(!decision.multiple);

    let error = store
        .answer_many(decision.id, vec![0, 1])
        .unwrap_err()
        .to_string();
    assert!(error.contains("single-select"), "{error}");
    // A refused set must leave the decision pending, not half-answered.
    assert!(store.get(decision.id).unwrap().answers.is_empty());
    assert!(!store.get(decision.id).unwrap().is_answered());

    let answered = store.answer(decision.id, 1).unwrap();
    assert_eq!(answered.answer, Some(1));
    assert!(answered.answers.is_empty());
}

#[test]
fn ask_and_wait_multi_returns_every_index_the_responder_picks() {
    struct PicksTwo;
    impl DecisionResponder for PicksTwo {
        fn respond(&self, request: &DecisionRequest<'_>) -> Option<DecisionReply> {
            // The responder must be told it is multiple, or a front end cannot
            // know to draw checkboxes.
            assert!(request.multiple);
            Some(DecisionReply::Many(vec![2, 0]))
        }
    }

    let api = DecisionApi::new();
    api.set_responder(Some(Arc::new(PicksTwo)));
    let waited = api.ask_and_wait_multi(
        "which extras?".to_string(),
        vec!["a".to_string(), "b".to_string(), "c".to_string()],
        "".to_string(),
        "sess",
        "label",
        Duration::from_millis(100),
        true,
    );
    let Waited::Answered { decision, .. } = waited else {
        panic!("expected Answered, got {waited:?}");
    };
    assert!(decision.multiple);
    assert_eq!(decision.answers, vec![0, 2]);
}

#[test]
fn ask_and_wait_multi_accepts_free_text_as_the_only_answer() {
    struct TypesInstead;
    impl DecisionResponder for TypesInstead {
        fn respond(&self, _request: &DecisionRequest<'_>) -> Option<DecisionReply> {
            Some(DecisionReply::Text("none of them".to_string()))
        }
    }

    let api = DecisionApi::new();
    api.set_responder(Some(Arc::new(TypesInstead)));
    let waited = api.ask_and_wait_multi(
        "which extras?".to_string(),
        vec!["a".to_string(), "b".to_string()],
        "".to_string(),
        "sess",
        "label",
        Duration::from_millis(100),
        true,
    );
    let Waited::Answered { decision, .. } = waited else {
        panic!("expected Answered, got {waited:?}");
    };
    // Exclusive rule: typing replaces the ticks, so exactly one answer form.
    assert!(decision.answers.is_empty());
    assert_eq!(decision.answer_text.as_deref(), Some("none of them"));
}
