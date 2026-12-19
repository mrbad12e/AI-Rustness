use super::*;

#[test]
fn run_notes_digest_empty_when_no_notes() {
    // The block must render to nothing, so callers can append it unconditionally
    // without leaving a blank section in a prompt or a report.
    assert_eq!(render_run_notes(&[], 0), "");
}

#[test]
fn run_notes_digest_truncates_long_subject_and_body() {
    let long_subject = "s".repeat(120);
    let long_line = "b".repeat(300);
    let text = render_run_notes(&[digest(&long_subject, &long_line)], 1);

    // Caps are 40 and 90 chars *including* the ellipsis that replaces the cut.
    let line = text.lines().nth(1).expect("one bullet");
    let (subject, first_line) = line
        .trim()
        .trim_start_matches('•')
        .split_once(" — ")
        .expect("subject and line are separated");
    assert_eq!(subject.trim().chars().count(), 40, "subject cap: {line:?}");
    assert_eq!(first_line.chars().count(), 90, "line cap: {line:?}");
    assert!(
        subject.trim().ends_with('…'),
        "a cut must be visible: {line:?}"
    );
    assert!(first_line.ends_with('…'), "a cut must be visible: {line:?}");
}

#[test]
fn run_notes_digest_caps_at_eight() {
    // The whole point is to cost less than the `note_search` it replaces, so the
    // count is capped even when the store returns more.
    let notes: Vec<NoteDigest> = (0..20)
        .map(|i| digest(&format!("subject {i}"), &format!("line {i}")))
        .collect();
    let text = render_run_notes(&notes, notes.len());
    // Counted separately from the total line count: a cap change should fail this
    // assertion, not arrive as a confusing mismatch with the notice below.
    let bullets = text
        .lines()
        .filter(|line| line.trim_start().starts_with('•'))
        .count();
    assert_eq!(bullets, 8, "at most 8 bullets: {text}");
}

#[test]
fn run_notes_digest_admits_when_more_exist() {
    // The digest used to clip silently, so a child could not know to call
    // `note_search`. It now says so, and as a lower bound: the caller only asks
    // the store for a probe of 9, so the true count may be higher.
    let eight: Vec<NoteDigest> = (0..8)
        .map(|i| digest(&format!("subject {i}"), &format!("line {i}")))
        .collect();

    let clipped = render_run_notes(&eight, 9);
    assert!(
        clipped.contains("at least 1 more note in this run"),
        "one note past the cap is singular: {clipped}"
    );

    let clipped = render_run_notes(&eight, 10);
    assert!(
        clipped.contains("at least 2 more notes in this run"),
        "two notes past the cap are plural: {clipped}"
    );

    // Exactly at the cap there is nothing to admit, so the line must not appear.
    let whole = render_run_notes(&eight, 8);
    assert!(
        !whole.contains("more note"),
        "a complete digest must not claim it was cut: {whole}"
    );
}
