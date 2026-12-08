use super::*;

#[test]
fn template_names_every_section_and_nothing_else() {
    // One list drives the template, the prompt and the checker, so a section the
    // model is not told about would fail every check.
    let text = handoff::template();
    for section in handoff::SECTIONS {
        assert!(text.contains(&format!("## {section}")), "{section} missing");
    }
    // A fresh template is *not* a valid handoff: the placeholders are the signal
    // that nothing has been written yet.
    let check = handoff::check(&text);
    assert!(!check.ok, "{check:?}");
    assert!(
        check.problems.iter().all(|p| p.contains("(fill in)")),
        "{check:?}"
    );
}


#[test]
fn a_filled_handoff_passes_the_check() {
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        text.push_str(&format!("## {section}\n- something real\n\n"));
    }
    let check = handoff::check(&text);
    assert!(check.ok, "{:?}", check.problems);
}


#[test]
fn a_missing_heading_is_reported_by_name() {
    // The failure this catches: the model dropped a section it was asked to keep,
    // and the file then reads as if that part of the work does not exist.
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS.iter().filter(|s| **s != "Gotchas") {
        text.push_str(&format!("## {section}\n- something\n\n"));
    }
    let check = handoff::check(&text);
    assert!(!check.ok);
    assert!(
        check.problems.iter().any(|p| p.contains("Gotchas")),
        "{:?}",
        check.problems
    );
}


#[test]
fn an_empty_heading_is_reported() {
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        text.push_str(&format!("## {section}\n"));
    }
    let check = handoff::check(&text);
    assert!(!check.ok);
    assert!(
        check.problems.iter().any(|p| p.contains("no content")),
        "{:?}",
        check.problems
    );
}


#[test]
fn an_oversized_handoff_is_refused() {
    // A handoff is an index. One that spends the context it exists to save is a
    // failure even when every section is present.
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        text.push_str(&format!("## {section}\n- {}\n\n", "x".repeat(2_000)));
    }
    let check = handoff::check(&text);
    assert!(!check.ok);
    assert!(
        check.problems.iter().any(|p| p.contains("chars")),
        "{:?}",
        check.problems
    );
}


