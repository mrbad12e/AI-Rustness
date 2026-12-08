use super::*;

#[test]
fn decision_pane_draws_pending_items_beside_transcript() {
    let mut app = App::new("t");
    app.apply(Update::Decisions(decisions(&[
        ("aaaa1111", "red or blue?", "the banner", false),
        ("bbbb2222", "vim or emacs?", "", true),
    ])));
    assert!(app.decisions_panel());

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("Decisions 1/2"), "{rendered}");
    assert!(rendered.contains("aaaa1111"), "{rendered}");
    assert!(rendered.contains("red or blue?"), "{rendered}");
}


#[test]
fn decision_modal_draws_question_and_numbered_options() {
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "the banner".to_string(),
        multiple: false,
    });

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 100, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("red or blue?"), "{rendered}");
    assert!(rendered.contains("context: the banner"), "{rendered}");
    assert!(rendered.contains("1. red"), "{rendered}");
    assert!(rendered.contains("2. blue"), "{rendered}");
    assert!(rendered.contains("3. type my own answer"), "{rendered}");
    // No digit shortcuts: the number row is selectable with ↑/↓, not pressed.
    assert!(!rendered.contains("[1-9]"), "{rendered}");
    assert!(rendered.contains("[↑/↓] move"), "{rendered}");
}


#[test]
fn decision_prompt_hides_the_right_column() {
    // While a decision is pending the docked right column takes no space:
    // no separator, no pane title, nothing.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "red or blue?".to_string(),
        options: vec!["red".to_string(), "blue".to_string()],
        context: "".to_string(),
        multiple: false,
    });

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(
        !rendered.contains("│"),
        "no right-column separator while a decision is pending: {rendered}"
    );
    assert!(
        !rendered.contains("Decisions"),
        "no decisions pane while a decision is pending: {rendered}"
    );
    assert!(
        !rendered.contains("TODOs"),
        "no todos pane while a decision is pending: {rendered}"
    );
    assert!(
        !rendered.contains("Sub-agents"),
        "no sub-agents pane while a decision is pending: {rendered}"
    );
    // The prompt itself must still appear docked above the input.
    assert!(rendered.contains("red or blue?"), "{rendered}");
    assert!(rendered.contains("1. red"), "{rendered}");
    assert!(rendered.contains("3. type my own answer"), "{rendered}");
}


#[test]
fn right_column_draws_when_no_prompt_is_open() {
    // The ambient decisions pane still draws its job when no turn is blocked.
    let mut app = App::new("t");
    app.apply(Update::Decisions(decisions(&[
        ("aaaa1111", "red or blue?", "the banner", false),
        ("bbbb2222", "vim or emacs?", "", true),
    ])));
    assert!(app.decision_prompt().is_none());

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(
        rendered.contains("│"),
        "separator must appear with the ambient pane: {rendered}"
    );
    assert!(rendered.contains("Decisions 1/2"), "{rendered}");
    assert!(rendered.contains("aaaa1111"), "{rendered}");
}


#[test]
fn decision_pane_draws_a_row_handle_once() {
    // The row used to interpolate the id twice (`{id} {question}  {id}`), so a
    // reader could not tell a handle from part of the question.
    let mut app = App::new("t");
    app.apply(Update::Decisions(decisions(&[(
        "aaaa1111",
        "red or blue?",
        "",
        false,
    )])));

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 120, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert_eq!(
        rendered.matches("aaaa1111").count(),
        1,
        "the short handle must appear once per row: {rendered}"
    );
}


#[test]
fn decision_modal_highlights_only_a_real_option() {
    // A question whose first words are numeric ("2023. plan?") used to be
    // mistaken for option 1 because the renderer sniffed the rendered text for
    // a `N.` prefix, so two rows looked selected at once.
    let mut app = App::new("t");
    app.show_decision_prompt(DecisionPrompt {
        id: "aaaa1111".to_string(),
        question: "2023. plan or 2024. plan?".to_string(),
        options: vec!["keep 2023".to_string(), "move to 2024".to_string()],
        context: String::new(),
        multiple: false,
    });

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 100, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert_eq!(
        rendered.matches('▸').count(),
        1,
        "exactly one option is the cursor: {rendered}"
    );
    assert!(rendered.contains("1. keep 2023"), "{rendered}");
}


#[test]
fn pickers_still_highlight_their_selection() {
    // The no-selection sentinel must not leak into the interactive pickers.
    let mut app = App::new("t");
    app.open_sessions(vec![
        SessionChoice {
            id: "aaaa".to_string(),
            title: "first".to_string(),
            detail: String::new(),
        },
        SessionChoice {
            id: "bbbb".to_string(),
            title: "second".to_string(),
            detail: String::new(),
        },
    ]);

    let mut buffer = Vec::new();
    draw(&mut buffer, &mut app, 80, 24).unwrap();
    let rendered = String::from_utf8_lossy(&buffer);
    assert!(rendered.contains("▸"), "{rendered}");
}


