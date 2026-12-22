use super::*;

#[test]
fn a_fenced_json_answer_and_a_wrapper_object_are_read() {
    // Models fence JSON and wrap it in an object; both are the same answer.
    let reply = "Here is my curation:\n```json\n{\"verdicts\": [{\"id\": \"n1\", \"verdict\": \"PROMOTE\", \"body\": \"the build is quiet\"}]}\n```\n";
    let verdicts = parse_verdicts(reply, &candidates());
    assert_eq!(verdicts.len(), 1, "{verdicts:?}");
    assert!(matches!(verdicts[0], Verdict::Promote { ref note_id, .. } if note_id == "n1"));
}

#[test]
fn a_compact_note_to_decision_map_is_read() {
    // The terse shape: keys are the prompt's note numbers, values the decision.
    // A bare `"promote"` has no body, so there is nothing durable to write and it
    // is dropped rather than promoted as an empty fact; the object form carries
    // one. That is the same conservatism as the line format's `PROMOTE 2 | fact |`.
    let reply = r#"{
		"1": "promote",
		"2": {"action": "promote", "kind": "gotcha", "body": "the build is quiet"},
		"3": {"action": "discard", "reason": "noise"}
	}"#;
    let verdicts = parse_json_verdicts(reply, &candidates());
    assert_eq!(verdicts.len(), 2, "{verdicts:?}");
    assert_eq!(
        verdicts[0],
        Verdict::Promote {
            note_id: "n2".to_string(),
            body: "the build is quiet".to_string(),
            kind: "gotcha".to_string(),
            merge_into: None,
        }
    );
    assert!(matches!(verdicts[1], Verdict::Discard { ref note_id, .. } if note_id == "n3"));
}

#[test]
fn json_verdicts_refer_to_notes_by_id_as_well_as_by_index() {
    let reply = r#"[{"note_id": "n2", "action": "discard", "reason": "known by id"}]"#;
    let verdicts = parse_verdicts(reply, &candidates());
    assert_eq!(verdicts.len(), 1, "{verdicts:?}");
    assert_eq!(verdicts[0].note_id(), "n2");
}

#[test]
fn the_line_format_wins_over_json_when_both_parse() {
    // The instructed format must not be shadowed by the fallback.
    let reply = "PROMOTE 1 | fact | from a line\n";
    let verdicts = parse_verdicts(reply, &candidates());
    assert_eq!(verdicts.len(), 1, "{verdicts:?}");
    assert_eq!(
        verdicts[0],
        Verdict::Promote {
            note_id: "n1".to_string(),
            body: "from a line".to_string(),
            kind: "fact".to_string(),
            merge_into: None,
        }
    );
}

#[test]
fn unusable_json_still_reports_nothing_rather_than_guessing() {
    // The caller treats an empty list as a failed pass, so this must stay empty:
    // silently promoting from an unreadable reply is the one outcome worse than
    // doing nothing.
    for reply in [
        r#"[{"note": 1, "action": "promote"}]"#, // no body
        r#"[{"note": 9, "action": "promote", "body": "out of range"}]"#,
        r#"[{"note": 1, "action": "maybe", "body": "unknown action"}]"#,
        r#"{"unrelated": true}"#,
        "not json at all",
    ] {
        assert!(
            parse_verdicts(reply, &candidates()).is_empty(),
            "{reply} produced a verdict"
        );
    }
}
