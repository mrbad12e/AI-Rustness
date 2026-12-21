use super::*;

#[test]
fn decision_api_round_trip_and_snapshot() {
    let api = DecisionApi::new();
    let _a = api
        .ask(
            "first".to_string(),
            vec!["a".to_string(), "b".to_string()],
            "".to_string(),
        )
        .unwrap();
    let b = api
        .ask(
            "second".to_string(),
            vec!["c".to_string(), "d".to_string()],
            "".to_string(),
        )
        .unwrap();
    api.answer(b.id, 0).unwrap();

    let snapshot = api.snapshot();
    assert_eq!(snapshot.items.len(), 1);
    assert_eq!(snapshot.items[0].question, "first");
    assert_eq!(snapshot.pending, 1);
    assert_eq!(snapshot.answered, 1);
    assert_eq!(snapshot.items[0].id, _a.id.short());

    let raw = api.snapshot_json();
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("snapshot json");
    assert_eq!(parsed["pending"], 1);
    assert_eq!(parsed["items"][0]["question"], "first");
    assert_eq!(parsed["items"][0]["id"], _a.id.short());
    assert_eq!(parsed["items"][0]["id"].as_str().unwrap().len(), 16);
}

#[test]
fn decision_api_validation_and_owner_scoping() {
    let api = DecisionApi::new();
    let leader = api
        .ask_owned(
            "leader plan".to_string(),
            vec!["a".to_string(), "b".to_string()],
            "".to_string(),
            "sess-leader",
            "leader",
        )
        .unwrap();
    let child = api
        .ask_owned(
            "explorer step".to_string(),
            vec!["c".to_string(), "d".to_string()],
            "".to_string(),
            "sess-explorer",
            "explorer",
        )
        .unwrap();

    assert_eq!(api.list_for(Some("sess-leader")).len(), 1);
    assert_eq!(api.list_for(Some("sess-explorer")).len(), 1);
    assert_eq!(api.stats_for(Some("sess-explorer")).total, 1);
    assert_eq!(api.stats_for(None).total, 2);

    let error = api
        .resolve_for(Some("sess-leader"), &child.id.to_string())
        .unwrap_err();
    assert!(error.to_string().contains("another session"), "{error}");
    assert_eq!(
        api.resolve_for(Some("sess-leader"), &leader.id.short())
            .unwrap(),
        leader.id
    );
}

#[test]
fn failed_mutations_do_not_notify() {
    let api = DecisionApi::new();
    let calls = Arc::new(Mutex::new(0usize));
    let counter = Arc::clone(&calls);
    api.set_listener(Some(Arc::new(move |_: DecisionSnapshot| {
        *counter.lock().unwrap() += 1;
    })));

    assert!(api.ask("q".to_string(), vec![], "".to_string()).is_err());
    assert_eq!(*calls.lock().unwrap(), 0);
}
