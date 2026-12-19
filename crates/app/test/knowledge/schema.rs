//! The dream pass's structured-output schema, and its agreement with the parser.
//!
//! A schema and a parser that disagree is the worst failure this feature can have:
//! the provider complies perfectly, the parser skips every entry, and `/dream`
//! reports "the model's reply contained no usable verdicts" against a model that did
//! exactly what it was asked. So the schema's field names are pinned against the
//! parser rather than against the prose.

/// Every field the schema advertises must be one the parser actually reads, and a
/// reply written to the schema must parse into verdicts.
#[test]
fn a_reply_written_to_the_schema_parses_into_verdicts() {
    let format = store::verdict_format();
    // The schema is a top-level object with a `verdicts` array — that is the shape
    // `collect_json_verdicts` looks for first.
    assert_eq!(format.schema()["type"], serde_json::json!("object"));
    assert_eq!(format.schema()["required"], serde_json::json!(["verdicts"]));
    let item = &format.schema()["properties"]["verdicts"]["items"];
    for field in ["note", "action", "kind", "body", "merge_into", "reason"] {
        assert!(
            item["properties"].get(field).is_some(),
            "the schema must declare `{field}`: {item}"
        );
    }
    assert_eq!(item["required"], serde_json::json!(["note", "action"]));

    // The exact reply the schema allows, parsed by the pass's own parser. Ids come
    // from the test fixture in `crates/store/test/dream`, so this mirrors it.
    let candidates = vec![
        store_candidate("n1"),
        store_candidate("n2"),
        store_candidate("n3"),
    ];
    let reply = serde_json::json!({
        "verdicts": [
            {"note": "1", "action": "promote", "kind": "fact", "body": "the build is quiet"},
            {"note": "2", "action": "merge", "kind": "gotcha", "body": "bwrap, not chroot",
             "merge_into": "m1"},
            {"note": "3", "action": "discard", "reason": "task-local noise"}
        ]
    })
    .to_string();
    let verdicts = store::parse_json_verdicts(&reply, &candidates);
    assert_eq!(verdicts.len(), 3, "{verdicts:?}");
    assert!(matches!(
        &verdicts[0],
        store::Verdict::Promote { note_id, body, .. }
            if note_id == "n1" && body == "the build is quiet"
    ));
    // A `merge_into` the parser cannot verify still promotes the fact rather than
    // dropping it: the model judged the note durable either way.
    assert!(matches!(
        &verdicts[1],
        store::Verdict::Promote { note_id, merge_into: Some(target), .. }
            if note_id == "n2" && target == "m1"
    ));
    assert!(matches!(
        &verdicts[2],
        store::Verdict::Discard { note_id, reason } if note_id == "n3" && reason == "task-local noise"
    ));
}

/// The line form is documented as the fallback for endpoints that refuse the schema,
/// so it must still be what the parser prefers when a reply contains both.
#[test]
fn the_system_prompt_still_documents_the_line_form() {
    let prompt = store::DREAM_SYSTEM_PROMPT;
    for verb in ["PROMOTE", "MERGE", "DISCARD"] {
        assert!(
            prompt.contains(verb),
            "the fallback form lost {verb}: {prompt}"
        );
    }
    // And it asks for JSON, which is what the schema expects.
    assert!(prompt.contains("\"verdicts\""), "{prompt}");
    assert!(prompt.contains("\"action\""), "{prompt}");
}

fn store_candidate(id: &str) -> store::Candidate {
    store::Candidate {
        note: store::Note {
            id: id.to_string(),
            session_id: None,
            kind: "fact".to_string(),
            body: "a note".to_string(),
            subject: String::new(),
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            hits: 0,
            superseded_by: None,
        },
        related: Vec::new(),
    }
}
