//! Tests for the TUI's permission approver.
//!
//! `TuiApprover` is the bridge between `chat::run_turn`'s polling and the modal
//! permission panel. It is easy to get wrong in a way no other test notices,
//! because the failure mode is invisible: the panel simply never appears and the
//! turn waits out `APPROVAL_TIMEOUT` (300 s) before denying. That is exactly what
//! a single "already asked" flag used to do — it raised the panel for the first
//! `ask` of a turn and swallowed every later one, so the second and later tools
//! needing approval hung with nothing on screen.

use permissions::{Action, Approval, ApprovalRequest, Approver};
use std::sync::mpsc::{Receiver, Sender};
use tui::Update;

use crate::TuiApprover;

/// An approver plus the two ends a test needs: the `Update` receiver the panel
/// arrives on, and the sender the UI would answer with.
fn harness() -> (TuiApprover, Sender<Approval>, Receiver<Update>) {
    let (updates_tx, updates) = std::sync::mpsc::channel();
    let (approver, answers, _admin) = TuiApprover::new(updates_tx);
    (approver, answers, updates)
}

/// Drains the prompts queued so far, as their summaries.
fn prompts(updates: &Receiver<Update>) -> Vec<String> {
    let mut found = Vec::new();
    while let Ok(update) = updates.try_recv() {
        if let Update::Permission { summary, .. } = update {
            found.push(summary);
        }
    }
    found
}

fn request<'a>(action: &'a Action, tool: &'a str) -> ApprovalRequest<'a> {
    ApprovalRequest {
        tool,
        actions: std::slice::from_ref(action),
        target: Some(action),
    }
}

#[test]
fn a_second_ask_in_the_same_turn_raises_a_second_prompt() {
    let (mut approver, answers, updates) = harness();

    let first = Action::write_file("docs/permissions.md");
    let second = Action::write_file("docs/tools.md");

    // First question: exactly one prompt, no answer yet.
    let ask = request(&first, "write_file");
    assert_eq!(approver.poll(&ask), None);
    assert_eq!(prompts(&updates), vec!["write docs/permissions.md"]);

    // Polling again for the same question must not re-raise it every 20 ms.
    assert_eq!(approver.poll(&ask), None);
    assert!(
        prompts(&updates).is_empty(),
        "the panel must not be re-sent"
    );

    // The user approves once.
    answers.send(Approval::Once).unwrap();
    assert_eq!(approver.poll(&ask), Some(Approval::Once));

    // Second question, same turn. This is the regression: the old single flag
    // stayed set, so no prompt was sent and the turn hung until the timeout.
    let ask = request(&second, "write_file");
    assert_eq!(approver.poll(&ask), None);
    assert_eq!(
        prompts(&updates),
        vec!["write docs/tools.md"],
        "a later ask in the same turn must raise its own panel"
    );
}

#[test]
fn a_denied_question_is_asked_again() {
    let (mut approver, answers, updates) = harness();

    let action = Action::write_file("src/main.rs");
    let ask = request(&action, "write_file");

    assert_eq!(approver.poll(&ask), None);
    assert_eq!(prompts(&updates), vec!["write src/main.rs"]);

    answers.send(Approval::Deny).unwrap();
    assert_eq!(approver.poll(&ask), Some(Approval::Deny));

    // Asked again after a denial, the panel must reappear: the previous one was
    // dismissed, so nothing is on screen to answer.
    assert_eq!(approver.poll(&ask), None);
    assert_eq!(
        prompts(&updates),
        vec!["write src/main.rs"],
        "a repeat of the same question needs a fresh panel"
    );
}

#[test]
fn a_different_target_is_a_different_question() {
    let (mut approver, _answers, updates) = harness();

    let write = Action::write_file("docs/tools.md");
    let command = Action::run_command("cargo test");

    assert_eq!(approver.poll(&request(&write, "write_file")), None);
    assert_eq!(approver.poll(&request(&command, "bash")), None);
    assert_eq!(
        prompts(&updates),
        vec!["write docs/tools.md", "command cargo test"],
        "a different tool and target must replace the panel"
    );
}
