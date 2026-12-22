//! Regression tests for the expanded /compact block, live and on resume.
use crate::session::push_compacted_boundary;
use store::{NewMessage, NewSession, Store};
use tui::App;

#[test]
fn compacted_boundary_shows_only_the_summary_live_and_on_resume() {
    let mut store = Store::open(":memory:").unwrap();
    let session = store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "test",
            cwd: "/tmp",
            system_prompt: "test",
            ..NewSession::default()
        })
        .unwrap();
    let calls = r#"[{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"x\"}"}}]"#;
    for (seq, message) in [
        NewMessage::user("raw question"),
        NewMessage::assistant(Some("raw answer"), None, None),
        NewMessage::assistant(None, Some(calls), None),
        NewMessage::tool("c1", "read_file", "raw tool output", false),
    ]
    .iter()
    .enumerate()
    {
        store
            .append_message(&session.id, seq as i64 + 1, message)
            .unwrap();
    }
    let summary =
        "## Objective\n- Fix the parser.\n\n## Important Context\n- Exact error retained.";
    store.save_compaction(&session.id, summary, 4).unwrap();

    // A live /compact still has the old Session value; startup with -c has a
    // freshly loaded one. Both must render the same saved summary, without stubs.
    let mut live = App::new("live");
    push_compacted_boundary(&store, &session, &mut live);
    let loaded = store.load_session(&session.id).unwrap();
    let mut resumed = App::new("resumed");
    push_compacted_boundary(&store, &loaded.session, &mut resumed);
    for app in [&live, &resumed] {
        assert_eq!(app.entries().len(), 1);
        let entry = &app.entries()[0];
        assert_eq!(entry.compacted.as_ref().unwrap().rows, 4);
        assert_eq!(
            entry.text,
            format!("What the model was given instead of these turns:\n{summary}\n")
        );
        for label in [
            "USER:",
            "ASSISTANT:",
            "TOOL (",
            "raw question",
            "raw answer",
            "raw tool output",
        ] {
            assert!(
                !entry.text.contains(label),
                "unexpected transcript preview: {}",
                entry.text
            );
        }
    }

    let updated = "## Objective\n- Ship the parser.";
    store.save_compaction(&session.id, updated, 4).unwrap();
    push_compacted_boundary(&store, &session, &mut live);
    assert_eq!(
        live.entries().len(),
        1,
        "new compaction replaces the boundary"
    );
    assert_eq!(
        live.entries()[0].text,
        format!("What the model was given instead of these turns:\n{updated}\n")
    );
    assert_eq!(
        store.compacted_messages(&session.id).unwrap().len(),
        4,
        "raw rows remain available in storage"
    );
}
