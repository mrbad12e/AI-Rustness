//! Unit tests for `decision`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
	assert!(store
		.ask(NewDecision::new("q".to_string(), vec![], "".to_string()))
		.is_err());
	// 1 option.
	assert!(store
		.ask(NewDecision::new("q".to_string(), vec!["a".to_string()], "".to_string()))
		.is_err());
	// 9 options.
	let nine: Vec<String> = (0..9).map(|i| format!("opt {i}")).collect();
	assert!(store
		.ask(NewDecision::new("q".to_string(), nine, "".to_string()))
		.is_err());
	// Empty question.
	assert!(store
		.ask(NewDecision::new("".to_string(), vec!["a".to_string(), "b".to_string()], "".to_string()))
		.is_err());
	// Empty option.
	assert!(store
		.ask(NewDecision::new(
			"q".to_string(),
			vec!["a".to_string(), "".to_string()],
			"".to_string()
		))
		.is_err());
	// Question too long.
	let long = "x".repeat(501);
	assert!(store
		.ask(NewDecision::new(long, vec!["a".to_string(), "b".to_string()], "".to_string()))
		.is_err());
	// Option too long.
	let long_opt = "x".repeat(201);
	assert!(store
		.ask(NewDecision::new(
			"q".to_string(),
			vec!["a".to_string(), long_opt],
			"".to_string()
		))
		.is_err());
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
		.ask(NewDecision::new("a".to_string(), vec!["x".to_string(), "y".to_string()], "".to_string()))
		.unwrap();
	let b = store
		.ask(NewDecision::new("b".to_string(), vec!["x".to_string(), "y".to_string()], "".to_string()))
		.unwrap();
	store.answer(b.id, 0).unwrap();

	let pending = store.pending();
	assert_eq!(pending.len(), 1);
	assert_eq!(pending[0].id, a.id);

	let all = store.list();
	assert_eq!(all.iter().map(|d| d.id).collect::<Vec<_>>(), vec![b.id, a.id]);
}

#[test]
fn stats_counts() {
	let store = MemoryDecisionStore::new();
	let _a = store
		.ask(NewDecision::new("a".to_string(), vec!["x".to_string(), "y".to_string()], "".to_string()))
		.unwrap();
	let b = store
		.ask(NewDecision::new("b".to_string(), vec!["x".to_string(), "y".to_string()], "".to_string()))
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
		.ask(NewDecision::new("a".to_string(), vec!["x".to_string(), "y".to_string()], "".to_string()))
		.unwrap();
	let _b = store
		.ask(NewDecision::new("b".to_string(), vec!["x".to_string(), "y".to_string()], "".to_string()))
		.unwrap();
	store.clear();
	assert_eq!(store.stats().total, 0);
}

#[test]
fn decision_short_id_is_16_chars() {
	let decision = Decision::new("q".to_string(), vec!["a".to_string(), "b".to_string()], "".to_string());
	assert_eq!(decision.id.short().len(), 16);
}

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
	assert!(
		matches!(result, Waited::Unavailable),
		"{result:?}"
	);
	// No responder and no listener: no sleep at all.
	assert!(
		start.elapsed() < std::time::Duration::from_secs(1),
		"ask_and_wait slept for {:?} with nobody to answer",
		start.elapsed()
	);
}

struct AlwaysAnswers;

impl DecisionResponder for AlwaysAnswers {
	fn respond(&self, _request: &DecisionRequest<'_>) -> Option<usize> {
		Some(0)
	}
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



#[test]
fn decision_api_round_trip_and_snapshot() {
	let api = DecisionApi::new();
	let _a = api
		.ask("first".to_string(), vec!["a".to_string(), "b".to_string()], "".to_string())
		.unwrap();
	let b = api
		.ask("second".to_string(), vec!["c".to_string(), "d".to_string()], "".to_string())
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
		api.resolve_for(Some("sess-leader"), &leader.id.short()).unwrap(),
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

#[test]
fn answer_by_number_indexes_the_pending_options() {
	let api = DecisionApi::new();
	api.set_ui_owner(Some("sess".to_string()));
	let first = api
		.ask_owned("first".to_string(), vec!["a".to_string(), "b".to_string()], "".to_string(), "sess", "label")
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
		.ask_owned("second".to_string(), vec!["c".to_string(), "d".to_string(), "e".to_string()], "".to_string(), "sess", "label")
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
	assert!(store
		.answer_text(decision.id, "still green".to_string())
		.is_err());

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
	assert!(store
		.answer_text(decision.id, long)
		.is_err());
	let ok = store.answer_text(decision.id, "  fine  ".to_string()).unwrap();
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
		.ask("which color?".to_string(), vec!["red".to_string(), "blue".to_string()], "".to_string())
		.unwrap();

	let id = decision.id;
	api.answer_with_text(id, "actually green".to_string()).unwrap();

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
	let api_clone = api.clone();
	api.set_responder(Some(Arc::new(AlwaysAnswersText { api: api_clone })));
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

struct AlwaysAnswersText {
	api: DecisionApi,
}

impl DecisionResponder for AlwaysAnswersText {
	fn respond(&self, request: &DecisionRequest<'_>) -> Option<usize> {
		// The TUI responder persists free text through `answer_with_text`
		// and returns `None`; `ask_and_wait`'s poll loop picks it up next
		// pass. Simulate that by storing the text ourselves here.
		if let Ok(id) = DecisionId::parse(request.id) {
			let _ = self.api.answer_with_text(id, "in my own words".to_string());
		}
		None
	}
}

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
