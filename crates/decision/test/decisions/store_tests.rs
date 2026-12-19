use super::*;

#[test]
fn ask_answer_round_trip() {
    let store = MemoryDecisionStore::new();
    let decision = store
        .ask(NewDecision::new(
            "which color?".to_string(),
            vec!["red".to_string(), "blue".to_string()],
            "the banner".to_string(),
        ))
        .unwrap();
    assert!(decision.answer.is_none());

    let answered = store.answer(decision.id, 1).unwrap();
    assert_eq!(answered.answer, Some(1));
    assert_eq!(answered.options[1], "blue");

    let got = store.get(decision.id).unwrap();
    assert_eq!(got.answer, Some(1));
}

#[test]
fn validation_rejects_bad_options_and_question() {
    let store = MemoryDecisionStore::new();

    // 0 options.
    assert!(
        store
            .ask(NewDecision::new("q".to_string(), vec![], "".to_string()))
            .is_err()
    );
    // 1 option.
    assert!(
        store
            .ask(NewDecision::new(
                "q".to_string(),
                vec!["a".to_string()],
                "".to_string()
            ))
            .is_err()
    );
    // 9 options.
    let nine: Vec<String> = (0..9).map(|i| format!("opt {i}")).collect();
    assert!(
        store
            .ask(NewDecision::new("q".to_string(), nine, "".to_string()))
            .is_err()
    );
    // Empty question.
    assert!(
        store
            .ask(NewDecision::new(
                "".to_string(),
                vec!["a".to_string(), "b".to_string()],
                "".to_string()
            ))
            .is_err()
    );
    // Empty option.
    assert!(
        store
            .ask(NewDecision::new(
                "q".to_string(),
                vec!["a".to_string(), "".to_string()],
                "".to_string()
            ))
            .is_err()
    );
    // Question too long.
    let long = "x".repeat(501);
    assert!(
        store
            .ask(NewDecision::new(
                long,
                vec!["a".to_string(), "b".to_string()],
                "".to_string()
            ))
            .is_err()
    );
    // Option too long.
    let long_opt = "x".repeat(201);
    assert!(
        store
            .ask(NewDecision::new(
                "q".to_string(),
                vec!["a".to_string(), long_opt],
                "".to_string()
            ))
            .is_err()
    );
}

#[test]
fn answer_validation() {
    let store = MemoryDecisionStore::new();
    let decision = store
        .ask(NewDecision::new(
            "q".to_string(),
            vec!["a".to_string(), "b".to_string()],
            "".to_string(),
        ))
        .unwrap();

    // Out of range index.
    assert!(store.answer(decision.id, 5).is_err());
    // Answering twice is rejected.
    store.answer(decision.id, 0).unwrap();
    assert!(store.answer(decision.id, 1).is_err());
    // Unknown id.
    let missing = DecisionId::new();
    assert!(store.answer(missing, 0).is_err());
}

#[test]
fn pending_filters_and_orders_newest_first() {
    let store = MemoryDecisionStore::new();
    let a = store
        .ask(NewDecision::new(
            "a".to_string(),
            vec!["x".to_string(), "y".to_string()],
            "".to_string(),
        ))
        .unwrap();
    let b = store
        .ask(NewDecision::new(
            "b".to_string(),
            vec!["x".to_string(), "y".to_string()],
            "".to_string(),
        ))
        .unwrap();
    store.answer(b.id, 0).unwrap();

    let pending = store.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, a.id);

    let all = store.list();
    assert_eq!(
        all.iter().map(|d| d.id).collect::<Vec<_>>(),
        vec![b.id, a.id]
    );
}

#[test]
fn stats_counts() {
    let store = MemoryDecisionStore::new();
    let _a = store
        .ask(NewDecision::new(
            "a".to_string(),
            vec!["x".to_string(), "y".to_string()],
            "".to_string(),
        ))
        .unwrap();
    let b = store
        .ask(NewDecision::new(
            "b".to_string(),
            vec!["x".to_string(), "y".to_string()],
            "".to_string(),
        ))
        .unwrap();
    store.answer(b.id, 0).unwrap();

    let stats = store.stats();
    assert_eq!(stats.total, 2);
    assert_eq!(stats.pending, 1);
    assert_eq!(stats.answered, 1);
}

#[test]
fn remove_and_clear() {
    let store = MemoryDecisionStore::new();
    let decision = store
        .ask(NewDecision::new(
            "q".to_string(),
            vec!["a".to_string(), "b".to_string()],
            "".to_string(),
        ))
        .unwrap();
    store.remove(decision.id).unwrap();
    assert!(store.get(decision.id).is_err());

    let store = MemoryDecisionStore::new();
    let _a = store
        .ask(NewDecision::new(
            "a".to_string(),
            vec!["x".to_string(), "y".to_string()],
            "".to_string(),
        ))
        .unwrap();
    let _b = store
        .ask(NewDecision::new(
            "b".to_string(),
            vec!["x".to_string(), "y".to_string()],
            "".to_string(),
        ))
        .unwrap();
    store.clear();
    assert_eq!(store.stats().total, 0);
}

#[test]
fn decision_short_id_is_16_chars() {
    let decision = Decision::new(
        "q".to_string(),
        vec!["a".to_string(), "b".to_string()],
        "".to_string(),
    );
    assert_eq!(decision.id.short().len(), 16);
}
