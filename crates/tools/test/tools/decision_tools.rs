use super::*;

#[test]
fn decision_ask_round_trip_and_validation() {
    let _guard = grant_guard();
    let _decisions = decision_guard();
    // No responder installed: fail open immediately, never hang.
    let owner = decision_owner_name();
    let text = with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool(
            "decision_ask",
            &serde_json::json!({
                "question": "which color?",
                "options": ["red", "blue"],
                "context": "the banner"
            }),
        )
    })
    .expect("decision_ask should return Ok (fail-open)");
    assert!(text.contains("no human is available in this run"), "{text}");

    // Validation: empty question.
    let error = with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool(
            "decision_ask",
            &serde_json::json!({"question": "", "options": ["a", "b"]}),
        )
    })
    .expect_err("empty question must be refused");
    assert!(error.contains("question"), "{error}");

    // Validation: one option.
    let error = with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool(
            "decision_ask",
            &serde_json::json!({"question": "q", "options": ["only one"]}),
        )
    })
    .expect_err("one option must be refused");
    assert!(error.contains("options"), "{error}");

    // Validation: empty option.
    let error = with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool(
            "decision_ask",
            &serde_json::json!({"question": "q", "options": ["a", ""]}),
        )
    })
    .expect_err("empty option must be refused");
    assert!(error.contains("option"), "{error}");

    // Validation: missing options.
    let error = execute_tool("decision_ask", &serde_json::json!({"question": "q"}))
        .expect_err("missing options must be refused");
    assert!(error.contains("options"), "{error}");

    // decision_list shows pending entries even though the ask returned fail-open.
    let listed = with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool("decision_list", &serde_json::json!({}))
    })
    .expect("list");
    assert!(listed.contains("owner: leader"), "{listed}");
    assert!(listed.contains("[pending] which color?"), "{listed}");
    assert!(listed.contains("list totals"), "{listed}");
}

#[test]
fn decision_list_totals_line() {
    let _guard = grant_guard();
    let _decisions = decision_guard();
    let owner = decision_owner_name();
    with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool(
            "decision_ask",
            &serde_json::json!({
                "question": "first",
                "options": ["a", "b"]
            }),
        )
        .expect("fail open without interactivity");
    });

    let listed = with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool("decision_list", &serde_json::json!({}))
    })
    .expect("list");
    assert!(listed.contains("owner: leader"), "{listed}");
    assert!(listed.contains("[pending] first"), "{listed}");
    assert!(listed.contains("list totals"), "{listed}");

    decision_api_handle().clear();
}

#[test]
fn multiple_ask_validates_with_its_own_name_and_fails_open() {
    let _guard = grant_guard();
    let _decisions = decision_guard();
    let owner = decision_owner_name();

    // Errors name `multiple_ask`, not `decision_ask`: a model that mixed the
    // two tools needs to know which one refused.
    let error = with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool(
            "multiple_ask",
            &serde_json::json!({"question": "", "options": ["a", "b"]}),
        )
    })
    .expect_err("empty question must be refused");
    assert!(error.starts_with("multiple_ask:"), "{error}");

    let error = with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool(
            "multiple_ask",
            &serde_json::json!({"question": "q", "options": ["a"]}),
        )
    })
    .expect_err("one option must be refused");
    assert!(error.contains("between 2 and 8"), "{error}");

    // No responder: fail open immediately, and the stored decision is multiple.
    let text = with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool(
            "multiple_ask",
            &serde_json::json!({"question": "which extras?", "options": ["docs", "tests"]}),
        )
    })
    .expect("multiple_ask should return Ok (fail-open)");
    assert!(text.contains("no human is available in this run"), "{text}");

    let stored = with_decision_owner(Some(&owner), Some("leader"), || {
        decision_api_handle().list_for(Some(&owner))
    });
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert!(stored[0].multiple);

    decision_api_handle().clear();
}

/// The end-to-end multi path: the tool blocks, the user ticks two options from
/// another thread (which is the real arrangement — the tool runs in
/// `spawn_blocking`), and the tool reports *both*, not just the first.
#[test]
fn multiple_ask_reports_every_ticked_option() {
    let _decisions = decision_guard();
    decision_api_handle().set_listener(Some(std::sync::Arc::new(|_| {})));
    let owner = decision_owner_name();
    decision_api_handle().set_ui_owner(Some(owner.clone()));

    let waiter = std::thread::spawn({
        let owner = owner.clone();
        move || {
            with_decision_owner(Some(&owner), Some("leader"), || {
                execute_tool(
                    "multiple_ask",
                    &serde_json::json!({
                        "question": "which extras?",
                        "options": ["docs", "tests", "changelog"],
                        "timeout_secs": 30
                    }),
                )
            })
        }
    });

    assert!(
        wait_for_pending(&owner),
        "multiple_ask never stored a decision"
    );
    let id = decision_api_handle()
        .list_for(Some(&owner))
        .into_iter()
        .find(|d| d.question == "which extras?")
        .expect("stored decision")
        .id;
    // Out of order, as a user clicking row 3 then row 1 would send.
    decision_api_handle()
        .answer_many(id, vec![2, 0])
        .expect("a set answer must be accepted");

    let text = waiter
        .join()
        .expect("the blocked tool thread must not panic")
        .expect("multiple_ask returns Ok once answered");
    assert_eq!(text, "the user chose: \"docs\", \"changelog\" (2 of 3)");

    decision_api_handle().set_listener(None);
    decision_api_handle().set_ui_owner(None);
    decision_api_handle().clear();
}

/// A free-text answer counts as answered: `decision_list` (default pending
/// filter) omits it, while `filter=answered` lists it with its text.
#[test]
fn decision_list_classifies_free_text_as_answered() {
    let _guard = grant_guard();
    let _decisions = decision_guard();
    let owner = decision_owner_name();
    with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool(
            "decision_ask",
            &serde_json::json!({
                "question": "which color?",
                "options": ["red", "blue"]
            }),
        )
        .expect("fail open without interactivity");
    });

    // The TUI's free-text path: `answer_with_text`, which leaves `answer`
    // as None but sets `answer_text`.
    let id = with_decision_owner(Some(&owner), Some("leader"), || {
        decision_api_handle()
            .list_for(Some(&owner))
            .into_iter()
            .find(|d| d.question == "which color?")
            .map(|d| d.id)
            .expect("stored decision")
    });
    decision_api_handle()
        .answer_with_text(id, "  actually green  ".to_string())
        .expect("free text accepted");

    // Pending filter omits it; the answered filter shows it with the text.
    let pending = with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool("decision_list", &serde_json::json!({"filter": "pending"}))
    })
    .expect("list");
    assert!(!pending.contains("actually green"), "{pending}");

    let answered = with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool("decision_list", &serde_json::json!({"filter": "answered"}))
    })
    .expect("list");
    assert!(answered.contains("actually green"), "{answered}");
    assert!(
        answered.contains("answered: \"actually green\""),
        "{answered}"
    );

    let totals = with_decision_owner(Some(&owner), Some("leader"), || {
        execute_tool("decision_list", &serde_json::json!({}))
    })
    .expect("list");
    assert!(
        totals.contains("1 total, 0 pending, 1 answered"),
        "{totals}"
    );

    decision_api_handle().clear();
}

/// The whole point of the feature, end to end: `decision_ask` blocks, the
/// *user* answers through the TUI's path, and the tool returns that option.
///
/// `answer_by_number` (what `/decide <n>` and the TUI panel call) is invoked
/// from another thread while this thread sits inside the tool — which is the
/// real arrangement, since the tool runs in `spawn_blocking` and the UI loop
/// answers from the main thread. Without the wait loop this test would hang
/// rather than fail, so it also serves as a deadlock check.
#[test]
fn decision_ask_returns_the_answer_a_user_submits() {
    let _decisions = decision_guard();
    // A listener is what makes the session count as interactive; the TUI
    // installs one to render the panel.
    decision_api_handle().set_listener(Some(std::sync::Arc::new(|_| {})));
    let owner = decision_owner_name();
    decision_api_handle().set_ui_owner(Some(owner.clone()));

    let waiter = std::thread::spawn({
        let owner = owner.clone();
        move || {
            with_decision_owner(Some(&owner), Some("leader"), || {
                execute_tool(
                    "decision_ask",
                    &serde_json::json!({
                        "question": "which layout?",
                        "options": ["grid", "list", "carousel"],
                        "timeout_secs": 1
                    }),
                )
            })
        }
    });

    // Even an old caller supplying a timeout cannot cut off the user's reply.
    assert!(
        wait_for_pending(&owner),
        "decision_ask never stored a decision"
    );
    std::thread::sleep(std::time::Duration::from_millis(1150));
    let decided = decision_api_handle()
        .answer_by_number(2)
        .expect("the user's answer must be accepted");
    assert_eq!(decided.answer, Some(1));

    let text = waiter
        .join()
        .expect("the blocked tool thread must not panic")
        .expect("decision_ask returns Ok once answered");
    assert_eq!(text, "the user chose: \"list\"");

    decision_api_handle().set_listener(None);
    decision_api_handle().set_ui_owner(None);
    decision_api_handle().clear();
}
