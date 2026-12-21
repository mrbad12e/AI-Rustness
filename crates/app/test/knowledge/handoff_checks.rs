use super::*;

fn append_section(text: &mut String, section: &str, body: &str) {
    text.push_str(&format!("## {section}\n"));
    if section == "Work State" {
        for nested in handoff::WORK_STATE_SECTIONS {
            text.push_str(&format!("### {nested}\n- {body}\n\n"));
        }
    } else {
        text.push_str(&format!("- {body}\n\n"));
    }
}

#[test]
fn template_names_every_section_and_work_state_subsection() {
    let text = handoff::template();
    for section in handoff::SECTIONS {
        assert!(text.contains(&format!("## {section}")), "{section} missing");
    }
    for nested in handoff::WORK_STATE_SECTIONS {
        assert!(text.contains(&format!("### {nested}")), "{nested} missing");
    }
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
        append_section(&mut text, section, "something real");
    }
    let check = handoff::check(&text);
    assert!(check.ok, "{:?}", check.problems);
}

#[test]
fn a_missing_heading_is_reported_by_name() {
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS
        .iter()
        .filter(|s| **s != "Important Context")
    {
        append_section(&mut text, section, "something");
    }
    let check = handoff::check(&text);
    assert!(!check.ok);
    assert!(
        check
            .problems
            .iter()
            .any(|p| p.contains("Important Context")),
        "{:?}",
        check.problems
    );
}

#[test]
fn a_missing_work_state_subsection_is_reported_by_name() {
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        if *section == "Work State" {
            text.push_str("## Work State\n### Completed\n- done\n\n### Active\n- active\n\n");
        } else {
            append_section(&mut text, section, "something");
        }
    }
    let check = handoff::check(&text);
    assert!(!check.ok);
    assert!(
        check.problems.iter().any(|p| p.contains("Blocked")),
        "{:?}",
        check.problems
    );
}

#[test]
fn an_empty_heading_is_reported() {
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        text.push_str(&format!("## {section}\n"));
        if *section == "Work State" {
            for nested in handoff::WORK_STATE_SECTIONS {
                text.push_str(&format!("###{nested}\n"));
            }
        }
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
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        append_section(&mut text, section, &"x".repeat(2_000));
    }
    let check = handoff::check(&text);
    assert!(!check.ok);
    assert!(
        check.problems.iter().any(|p| p.contains("chars")),
        "{:?}",
        check.problems
    );
}
