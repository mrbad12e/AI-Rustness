//! Tests for how the TUI presents a `/schedule` report.
//!
//! This is thin code with one real trap, and the trap is invisible in the REPL: the
//! TUI has two ways to show text, and they differ not in style but in whether the
//! previous block survives.
//!
//! * `Update::Info` **appends** a row.
//! * `Update::InfoBlock` **replaces** the last block it pushed.
//!
//! A report (`/schedule list`, `/schedule log`, a run's outcome) wants replacement,
//! or a repeated listing stacks an equally tall copy every time. A confirmation
//! (`/schedule add`) must **not** use it: the first version routed every verb
//! through `InfoBlock`, so `/schedule log` right after `/schedule run` erased the
//! run's output, and `/schedule list` erased the `Added schedule …` line the user
//! was comparing against. The fake-model fixture caught it; this pins it.

use tui::{App, Role, Update};

use crate::push_schedule_report;

/// The transcript as `(role, text)`, which is the whole observable.
fn transcript(app: &App) -> Vec<(Role, String)> {
    app.entries()
        .iter()
        .map(|entry| (entry.role, entry.text.clone()))
        .collect()
}

#[test]
fn a_report_is_one_entry_whose_first_line_is_the_title() {
    let mut app = App::new("test");
    // The shape `app::schedule::report_lines` really produces: a header, then the
    // runs indented by four spaces.
    let lines = vec![
        "nightly                  task     propose   every  1440m  next 2026-12-08T07:00:00Z  enabled"
            .to_string(),
        "    2026-12-08T07:00:00Z proposed  proposal: add a `tests` row".to_string(),
        "    2026-12-08T06:00:00Z ok        applied 'nightly'".to_string(),
    ];
    push_schedule_report(&mut app, &lines);

    let entries = transcript(&app);
    assert_eq!(entries.len(), 1, "a report is one entry: {entries:?}");
    assert_eq!(entries[0].0, Role::Info);
    let text = &entries[0].1;
    // The run lines are re-indented under the header rather than keeping the
    // formatter's own four spaces, which exist only to line up a whole listing.
    assert!(text.starts_with("nightly"), "{text}");
    assert!(
        text.contains("\n2026-12-08T07:00:00Z proposed"),
        "a run row follows its header on its own line: {text}"
    );
    assert!(
        text.contains("\n2026-12-08T06:00:00Z ok"),
        "every run row is kept: {text}"
    );
    assert!(
        !text.contains("\n    "),
        "the formatter's indent is trimmed: {text}"
    );
}

#[test]
fn a_second_report_replaces_the_first_instead_of_stacking() {
    // This is the behaviour `InfoBlock` exists for.
    let mut app = App::new("test");
    push_schedule_report(&mut app, &["first report".to_string()]);
    push_schedule_report(&mut app, &["second report".to_string()]);
    let entries = transcript(&app);
    assert_eq!(
        entries.len(),
        1,
        "the old report must not survive: {entries:?}"
    );
    assert_eq!(entries[0].1, "second report");
}

#[test]
fn a_confirmation_before_a_report_is_not_erased() {
    // The bug: `push_info_block` only supersedes a block it pushed itself, but the
    // *first* report after a plain `Info` row would still be a second entry — so
    // what matters is that the confirmation is still there afterwards.
    let mut app = App::new("test");
    app.apply(Update::Info(
        "Added schedule 'nightly' (mode propose).".to_string(),
    ));
    push_schedule_report(
        &mut app,
        &["nightly  task  every 1440m  enabled".to_string()],
    );
    let entries = transcript(&app);
    let texts: Vec<&str> = entries.iter().map(|(_, text)| text.as_str()).collect();
    assert!(
        texts
            .iter()
            .any(|text| text.contains("Added schedule 'nightly'")),
        "the confirmation was erased: {texts:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("every 1440m")),
        "the report is missing: {texts:?}"
    );
}

#[test]
fn an_empty_report_pushes_nothing_rather_than_a_blank_row() {
    let mut app = App::new("test");
    push_schedule_report(&mut app, &[]);
    assert!(app.entries().is_empty(), "{:?}", transcript(&app));
}
