use super::*;

#[test]
fn prepare_seeds_the_template_only_once() {
    let dir = project();
    let launch = dir_of(&dir);
    let (first, seeded) = crate::handoff::clear_prepare(&launch).unwrap();
    assert!(seeded, "a project with no handoff gets the template");
    assert!(first.contains("## Objective"), "{first}");

    let (second, seeded_again) = crate::handoff::clear_prepare(&launch).unwrap();
    assert!(
        !seeded_again,
        "a second run must not overwrite real content"
    );
    assert_eq!(first, second);
}

#[test]
fn finish_refuses_an_unwritten_handoff_and_keeps_the_session() {
    // This is the guard that a single blind `write_file` cannot give: the file is
    // read back, and an unfilled template means the reset must not happen.
    let dir = project();
    let launch = dir_of(&dir);
    crate::handoff::clear_prepare(&launch).unwrap();
    let error = crate::handoff::clear_finish(&launch, "")
        .unwrap_err()
        .to_string();
    assert!(error.contains("not a usable handoff"), "{error}");
    assert!(error.contains("(fill in)"), "{error}");
}

#[test]
fn finish_appends_the_facts_and_reports_the_size() {
    let dir = project();
    let launch = dir_of(&dir);
    crate::handoff::clear_prepare(&launch).unwrap();
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        text.push_str(&format!("## {section}\n"));
        if *section == "Work State" {
            for nested in handoff::WORK_STATE_SECTIONS {
                text.push_str(&format!("### {nested}\n- real content\n\n"));
            }
        } else {
            text.push_str(&format!("- real content\n\n"));
        }
    }
    handoff::write(&handoff::path_for(&launch), &text).unwrap();

    let history = vec![chat_protocol::ChatMessage::from_response(
        chat_protocol::Role::ASSISTANT,
        None,
        vec![chat_protocol::ToolCall::function(
            "1",
            "bash",
            // A *non-routine* command: `cargo build` alone is filtered out of the
            // facts (the project's AGENTS.md already documents it), so asserting
            // on it measured the filter rather than the append.
            r#"{"command":"cargo build -p store"}"#,
        )],
    )];
    let outcome =
        crate::handoff::clear_finish(&launch, &crate::handoff::fact_sections(&history)).unwrap();
    assert!(outcome.facts_appended);
    assert!(outcome.chars > 0);
    let on_disk = handoff::read(&launch);
    assert!(on_disk.contains("cargo build -p store"), "{on_disk}");
}

#[test]
fn an_unwritten_handoff_is_not_read_back_as_a_handoff() {
    // The file is written *before* it is verified, so a `/clear` that fails leaves
    // the seeded template on disk. Reading it back verbatim is what injected a page
    // of empty headings into every later session in the directory.
    let dir = project();
    let launch = dir_of(&dir);
    handoff::clear_prepare(&launch).unwrap();
    assert!(
        handoff::read(&launch).is_empty(),
        "the seeded template must not be served as a handoff"
    );
}

#[test]
fn discarding_an_unwritten_handoff_leaves_nothing_to_inject() {
    let dir = project();
    let launch = dir_of(&dir);
    handoff::clear_prepare(&launch).unwrap();
    assert!(handoff::discard_unwritten(&launch).unwrap());
    assert!(!handoff::path_for(&launch).exists());
    // Nothing left to discard a second time.
    assert!(!handoff::discard_unwritten(&launch).unwrap());
}

#[test]
fn discarding_never_removes_a_handoff_that_was_written() {
    // The dangerous half: a `/clear` that fails the *checker* after a real file was
    // already on disk must keep that file. It is the only record of the session.
    let dir = project();
    let launch = dir_of(&dir);
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        text.push_str(&format!("## {section}\n"));
        if *section == "Work State" {
            for nested in handoff::WORK_STATE_SECTIONS {
                text.push_str(&format!("### {nested}\n- real content\n\n"));
            }
        } else {
            text.push_str(&format!("- real content\n\n"));
        }
    }
    handoff::write(&handoff::path_for(&launch), &text).unwrap();
    assert!(!handoff::discard_unwritten(&launch).unwrap());
    assert!(handoff::read(&launch).contains("real content"));
}

#[test]
fn a_leftover_template_is_still_a_file_to_edit_rather_than_reseeded() {
    // After a failed `/clear` the skeleton is already on disk, so a second attempt
    // reports "not seeded" but must still hand the model the file it will edit.
    let dir = project();
    let launch = dir_of(&dir);
    handoff::clear_prepare(&launch).unwrap();
    let (existing, seeded) = handoff::clear_prepare(&launch).unwrap();
    assert!(!seeded);
    assert!(existing.contains("## Objective"), "{existing}");
    // It is served as `read` sees it — empty — so the prompt does not claim content
    // the next session would never receive.
    assert!(handoff::read(&launch).is_empty());
}

#[test]
fn only_an_unwritten_body_is_called_unwritten() {
    assert!(handoff::is_unwritten(""));
    assert!(handoff::is_unwritten(&handoff::template()));
    let mut filled = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        filled.push_str(&format!("## {section}\n"));
        if *section == "Work State" {
            for nested in handoff::WORK_STATE_SECTIONS {
                filled.push_str(&format!("### {nested}\n- something real\n\n"));
            }
        } else {
            filled.push_str("- something real\n\n");
        }
    }
    assert!(!handoff::is_unwritten(&filled));
}

// ----------------------------------------------------------------- the memory
