use super::*;

#[test]
fn promote_merge_and_discard_are_parsed() {
    let reply = "\
PROMOTE 1 | fact | cargo test takes about 40 seconds on this machine
MERGE 2 INTO memory-abc | gotcha | bash runs under bwrap, so its /tmp is private
DISCARD 3 | task-local progress note
";
    let verdicts = parse_verdicts(reply, &candidates());
    assert_eq!(verdicts.len(), 3, "{verdicts:?}");
    assert_eq!(
        verdicts[0],
        Verdict::Promote {
            note_id: "n1".to_string(),
            body: "cargo test takes about 40 seconds on this machine".to_string(),
            kind: "fact".to_string(),
            merge_into: None,
        }
    );
    assert_eq!(
        verdicts[1],
        Verdict::Promote {
            note_id: "n2".to_string(),
            body: "bash runs under bwrap, so its /tmp is private".to_string(),
            kind: "gotcha".to_string(),
            merge_into: Some("memory-abc".to_string()),
        }
    );
    assert!(matches!(verdicts[2], Verdict::Discard { ref note_id, .. } if note_id == "n3"));
}

#[test]
fn markdown_bullets_and_lowercase_are_tolerated() {
    // Models wrap answers in lists regardless of instructions; rejecting those
    // would make the pass silently do nothing.
    let reply = "- promote 1 | fact | the build is quiet\n* DISCARD 3 | noise\n";
    let verdicts = parse_verdicts(reply, &candidates());
    assert_eq!(verdicts.len(), 2, "{verdicts:?}");
}

#[test]
fn malformed_lines_are_skipped_rather_than_guessed() {
    // A garbled reply must not become permanent memory.
    let reply = "\
PROMOTE 1
PROMOTE x | fact | not a number
PROMOTE 9 | fact | out of range
PROMOTE 2 | fact |
PROMOTE 2 | | missing kind falls back to fact
I think note 3 is fine.
";
    let verdicts = parse_verdicts(reply, &candidates());
    assert_eq!(verdicts.len(), 1, "{verdicts:?}");
    assert_eq!(
        verdicts[0],
        Verdict::Promote {
            note_id: "n2".to_string(),
            body: "missing kind falls back to fact".to_string(),
            kind: "fact".to_string(),
            merge_into: None,
        }
    );
}

#[test]
fn only_the_first_verdict_for_a_note_is_used() {
    let reply = "DISCARD 1 | first\nPROMOTE 1 | fact | second\n";
    let verdicts = parse_verdicts(reply, &candidates());
    assert_eq!(verdicts.len(), 1);
    assert!(matches!(verdicts[0], Verdict::Discard { .. }));
}

#[test]
fn a_json_answer_is_read_when_no_line_parses() {
    // Regression: a model that answered in JSON produced zero verdicts, so the
    // whole pass failed with "no usable verdicts" even though every fact was
    // present and actionable.
    let reply = r#"[
		{"note": 1, "action": "promote", "kind": "fact", "body": "cargo test takes about 40 seconds"},
		{"note": 2, "action": "merge", "merge_into": "memory-abc", "kind": "gotcha", "body": "bash runs under bwrap"},
		{"note": 3, "action": "discard", "reason": "task-local progress note"}
	]"#;
    let verdicts = parse_verdicts(reply, &candidates());
    assert_eq!(verdicts.len(), 3, "{verdicts:?}");
    assert_eq!(
        verdicts[0],
        Verdict::Promote {
            note_id: "n1".to_string(),
            body: "cargo test takes about 40 seconds".to_string(),
            kind: "fact".to_string(),
            merge_into: None,
        }
    );
    assert_eq!(
        verdicts[1],
        Verdict::Promote {
            note_id: "n2".to_string(),
            body: "bash runs under bwrap".to_string(),
            kind: "gotcha".to_string(),
            merge_into: Some("memory-abc".to_string()),
        }
    );
    assert!(matches!(verdicts[2], Verdict::Discard { ref note_id, .. } if note_id == "n3"));
}
