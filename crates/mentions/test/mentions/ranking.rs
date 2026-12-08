use super::*;

#[test]
fn suggest_ranks_prefixes_and_lists_agents_first() {
    let entries = vec![
        MentionEntry::file("src/review/report.rs"),
        MentionEntry::agent("reviewer", "reviews code"),
        MentionEntry::directory("src"),
        MentionEntry::file("docs/notes.md"),
    ];
    let query = MentionQuery {
        start: 0,
        target: "rev".to_string(),
        quoted: false,
    };

    let ranked = suggest(&query, &entries);
    assert_eq!(ranked[0].target, "reviewer");
    assert_eq!(ranked[0].kind, MentionKind::Agent);
    assert_eq!(ranked[1].target, "src/review/report.rs");
    // A non-matching path is filtered out entirely.
    assert!(!ranked.iter().any(|entry| entry.target == "docs/notes.md"));
}


#[test]
fn an_empty_query_offers_everything() {
    let entries = vec![
        MentionEntry::agent("reviewer", "reviews code"),
        MentionEntry::file("src/main.rs"),
    ];
    let query = MentionQuery {
        start: 0,
        target: String::new(),
        quoted: false,
    };

    assert_eq!(suggest(&query, &entries).len(), 2);
}


#[test]
fn kind_labels_are_short() {
    assert_eq!(MentionKind::Agent.label(), "agent");
    assert_eq!(MentionKind::File.label(), "file");
    assert_eq!(MentionKind::Directory.label(), "dir");
}
// ------------------------------------------------------------------ walking


