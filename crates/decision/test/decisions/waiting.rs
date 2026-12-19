use super::*;

#[test]
fn ask_and_wait_returns_unavailable_immediately_without_interactivity() {
    let api = DecisionApi::new();
    let start = Instant::now();
    let result = api.ask_and_wait(
        "pick one".to_string(),
        vec!["a".to_string(), "b".to_string()],
        "".to_string(),
        "sess",
        "label",
        Duration::from_secs(300),
    );
    assert!(matches!(result, Waited::Unavailable), "{result:?}");
    // No responder and no listener: no sleep at all.
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "ask_and_wait slept for {:?} with nobody to answer",
        start.elapsed()
    );
}

#[test]
fn ask_and_wait_answers_when_responder_answers() {
    let api = DecisionApi::new();
    api.set_responder(Some(Arc::new(AlwaysAnswers)));
    let result = api.ask_and_wait(
        "pick one".to_string(),
        vec!["a".to_string(), "b".to_string()],
        "".to_string(),
        "sess",
        "label",
        Duration::from_secs(300),
    );
    let Waited::Answered { decision, index } = result else {
        panic!("expected Answered, got {result:?}");
    };
    assert_eq!(index, 0);
    assert_eq!(decision.answer, Some(0));
}

#[test]
fn ask_and_wait_times_out_without_responder_but_with_listener() {
    let api = DecisionApi::new();
    let seen = Arc::new(Mutex::new(0usize));
    let sink = Arc::clone(&seen);
    api.set_listener(Some(Arc::new(move |_: DecisionSnapshot| {
        *sink.lock().unwrap() += 1;
    })));
    let result = api.ask_and_wait(
        "pick one".to_string(),
        vec!["a".to_string(), "b".to_string()],
        "".to_string(),
        "sess",
        "label",
        Duration::from_millis(100),
    );
    let Waited::TimedOut { secs } = result else {
        panic!("expected TimedOut, got {result:?}");
    };
    assert_eq!(secs, 0);
}
