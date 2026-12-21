use super::*;

#[test]
fn decisions_from_json_parses_the_snapshot() {
    let raw = r#"{"items":[
        {"id":"aaaa1111","question":"red or blue?","options":["red","blue"],"context":"the banner","answer":null,"owner":"s1","owner_label":"leader"}
    ],"pending":1,"answered":0,"main_owner":"s1"}"#;
    let parsed = Decisions::from_json(raw).expect("snapshot parses");
    assert_eq!(parsed.pending, 1);
    assert_eq!(parsed.items[0].question, "red or blue?");
    assert_eq!(parsed.items[0].options, vec!["red", "blue"]);
    assert_eq!(parsed.main_owner.as_deref(), Some("s1"));
}

#[test]
fn decisions_from_json_reads_answer_text() {
    let raw = r#"{"items":[
        {"id":"aaaa1111","question":"color?","options":["red","blue"],"context":"","answer":null,"answer_text":"actually green","owner":"","owner_label":""}
    ],"pending":1,"answered":0}"#;
    let parsed = Decisions::from_json(raw).expect("snapshot parses");
    assert_eq!(
        parsed.items[0].answer_text.as_deref(),
        Some("actually green")
    );
}

#[test]
fn decisions_from_json_rejects_malformed_input() {
    assert!(Decisions::from_json("not json").is_none());
    assert!(Decisions::from_json("{}").is_none());
    assert!(Decisions::from_json(r#"{"items":[{"id":"x"}]}"#).is_none());
    // Missing required field: options must be an array of strings.
    assert!(Decisions::from_json(
        r#"{"items":[{"id":"x","question":"q","options":"not an array","context":"","answer":null}]}"#
    )
    .is_none());
}

#[test]
fn decision_prompt_opens_and_closes() {
    let mut app = App::new("t");
    assert!(app.decision_prompt().is_none());

    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "the banner".to_string(),
        multiple: false,
    });
    assert!(app.decision_prompt().is_some());
    assert_eq!(app.decision_cursor(), 0);

    app.clear_decision_prompt();
    assert!(app.decision_prompt().is_none());
    assert_eq!(app.decision_cursor(), 0);
}

#[test]
fn decision_cursor_moves_and_clamps() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string(), "green".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.decision_cursor(), 2);

    // Down past the last option reaches the extra "type my own answer" row.
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.decision_cursor(), 3);

    // Past the extra row: clamped at options.len().
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.decision_cursor(), 3);

    app.handle_key(key(KeyCode::Up));
    app.handle_key(key(KeyCode::Up));
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.decision_cursor(), 0);

    // Past the first option: clamped at 0.
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.decision_cursor(), 0);
}

#[test]
fn enter_on_an_option_emits_decide() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Some(Action::Decide(1)));
    assert_eq!(app.decision_cursor(), 1);
    assert_eq!(app.input(), "");
}

#[test]
fn enter_on_the_extra_row_emits_decide_free() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    // Type the answer, move to the extra row, then Enter submits it.
    app.set_input("actually green".to_string());
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Down));
    }
    assert_eq!(app.decision_cursor(), 2);
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideFree("actually green".to_string()))
    );
    assert_eq!(app.input(), "");
}

#[test]
fn enter_on_the_extra_row_with_empty_input_submits_nothing() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    // Move to the extra row with nothing typed: Enter must not submit.
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Down));
    }
    assert_eq!(app.decision_cursor(), 2);
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert!(app.decision_prompt().is_some());

    // Typed text is the answer: Enter on an option row must not discard it.
    // (The old behaviour submitted the row and dropped the text, so a typed
    // option number vanished instead of answering.)
    app.handle_key(key(KeyCode::Up));
    assert_eq!(app.decision_cursor(), 1);
    app.set_input("typed answer");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideFree("typed answer".to_string()))
    );
    assert_eq!(app.input(), "");
    // `handle_key` returns the action; the caller clears the prompt.
    assert!(app.decision_prompt().is_some());
}

#[test]
fn enter_on_an_option_row_with_no_typing_still_picks_that_row() {
    // The common case is unchanged: nothing typed, Enter takes the cursor.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Some(Action::Decide(0)));
}

#[test]
fn typed_j_and_k_reach_the_input_instead_of_moving_the_cursor() {
    // Regression: `j`/`k` used to move the decision selection, so a free
    // answer containing them lost the letters ("keyword" typed as "eyword").
    // Only Up/Down move the cursor now; every printable key reaches the input.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "which keyword?".to_string(),
        options: vec!["keyword-lima".to_string(), "keyword-mike".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    for ch in "keyword".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.input(), "keyword");
    assert_eq!(app.decision_cursor(), 0);
}

#[test]
fn typed_j_and_k_stay_text_in_a_multiple_prompt_and_do_not_move_the_cursor() {
    // The same regression as the single-select case, but on the prompt where a
    // printable key also has a side effect: typing discards the ticks, so a
    // `j`/`k` that moved the cursor would silently move the selection and
    // untick a row at once. Only Up/Down move; every printable key is text.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "bbbb2222".to_string(),
        question: "which keyword?".to_string(),
        options: vec!["keyword-lima".to_string(), "keyword-mike".to_string()],
        context: "".to_string(),
        multiple: true,
    });

    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0]);

    for ch in "jk".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.input(), "jk");
    assert_eq!(app.decision_cursor(), 0, "j/k must not move the selection");
    assert!(
        app.decision_ticks().is_empty(),
        "typing must discard the ticks"
    );

    // Up/Down are still the only way to move, and a multiple prompt has no
    // extra "type my own answer" row: the last row is the final option.
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.decision_cursor(), 1);
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.decision_cursor(), 1);

    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideFree("jk".to_string()))
    );
}

#[test]
fn multiple_prompt_lets_a_typed_answer_contain_spaces() {
    // Regression: `Space` was consumed as the tick key whenever the prompt was
    // multiple-select, even mid-typing. A typed "no solution" became
    // "nosolution" plus a tick on the row under the cursor, and that tick made
    // Enter submit the ticks and throw the typed text away — so a free-text
    // answer to a multiple_ask could not be written at all.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "bbbb2222".to_string(),
        question: "which extras?".to_string(),
        options: vec!["docs".to_string(), "tests".to_string()],
        context: "".to_string(),
        multiple: true,
    });

    // The tick key still works on an empty line.
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0]);

    for ch in "no solution".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.input(), "no solution", "spaces must reach the input");
    assert_eq!(
        app.decision_cursor(),
        0,
        "spaces must not move the selection"
    );
    assert!(
        app.decision_ticks().is_empty(),
        "the first character must discard the ticks"
    );

    // Nothing is ticked, so Enter submits what was typed, spaces and all.
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideFree("no solution".to_string()))
    );
    assert_eq!(app.input(), "");
}

#[test]
fn clearing_the_input_brings_the_tick_key_back() {
    // The tick key is gated on an empty input line. Clearing the line with
    // Ctrl-U must therefore restore it, or a multiple prompt becomes
    // tick-only after the first keystroke, and text-only thereafter — with no
    // way back to a set answer.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "bbbb2222".to_string(),
        question: "which extras?".to_string(),
        options: vec!["docs".to_string(), "tests".to_string()],
        context: "".to_string(),
        multiple: true,
    });

    for ch in "maybe".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    // Mid-typing, a space is text.
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.input(), "maybe ");

    app.handle_key(ctrl(KeyCode::Char('u')));
    assert_eq!(app.input(), "");

    // Empty again: Space ticks instead of typing, and the set submits.
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0]);
    assert_eq!(app.input(), "");
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideMulti(vec![0]))
    );
}

#[test]
fn multiple_prompt_ticks_with_space_and_submits_with_enter() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "bbbb2222".to_string(),
        question: "which extras?".to_string(),
        options: vec![
            "docs".to_string(),
            "tests".to_string(),
            "changelog".to_string(),
        ],
        context: "".to_string(),
        multiple: true,
    });

    // Space ticks the row under the cursor and must not leak into the input;
    // a space counted as "typed something" would clear the tick it just set.
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0]);
    assert_eq!(app.input(), "");

    // Down, tick again: the set accumulates and stays in option order.
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0, 2]);

    // Space on a ticked row unticks it; the rest of the set is untouched.
    app.handle_key(key(KeyCode::Up));
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0, 1, 2]);
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0, 2]);

    // The cursor never reaches an extra "type my own answer" row here: the last
    // selectable row is the final option.
    for _ in 0..10 {
        app.handle_key(key(KeyCode::Down));
    }
    assert_eq!(app.decision_cursor(), 2);

    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideMulti(vec![0, 2]))
    );
}

#[test]
fn typing_a_free_answer_clears_the_ticks_in_a_multiple_prompt() {
    // The exclusive rule: Enter submits either the ticks or the text, never
    // both, so starting to type has to discard the ticks.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "bbbb2222".to_string(),
        question: "which extras?".to_string(),
        options: vec!["docs".to_string(), "tests".to_string()],
        context: "".to_string(),
        multiple: true,
    });

    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.decision_ticks(), vec![0]);

    app.handle_key(key(KeyCode::Char('n')));
    app.handle_key(key(KeyCode::Char('o')));
    assert_eq!(app.input(), "no");
    assert!(
        app.decision_ticks().is_empty(),
        "typing must discard the ticks"
    );

    // With nothing ticked, Enter submits the typed text instead.
    assert_eq!(
        app.handle_key(key(KeyCode::Enter)),
        Some(Action::DecideFree("no".to_string()))
    );
}

#[test]
fn multiple_prompt_with_nothing_ticked_or_typed_does_not_submit() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "bbbb2222".to_string(),
        question: "which extras?".to_string(),
        options: vec!["docs".to_string(), "tests".to_string()],
        context: "".to_string(),
        multiple: true,
    });

    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert!(app.decision_prompt().is_some());
}

#[test]
fn space_is_not_a_toggle_on_a_single_select_prompt() {
    // Space belongs to the tick list only; on a single-select prompt it is an
    // ordinary character for the free-text answer.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.input(), " ");
    assert!(app.decision_ticks().is_empty());
}

#[test]
fn decision_modal_wins_over_permission_panel() {
    // A decision modal interrupts everything else: opening it while a
    // permission prompt is on screen replaces it.
    let mut app = App::new("t");
    app.show_permission("bash", "rm -rf target");
    assert!(app.permission_prompt().is_some());

    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });
    assert!(app.permission_prompt().is_none());
    assert!(app.decision_prompt().is_some());
    assert!(app.has_overlay());
}

#[test]
fn esc_is_ignored_while_decision_modal_is_open() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    // Esc must not dismiss the modal.
    assert_eq!(app.handle_key(key(KeyCode::Esc)), None);
    assert!(app.decision_prompt().is_some());
}
