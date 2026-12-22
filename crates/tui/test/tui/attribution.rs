use super::*;

#[test]
fn attribution_stamps_entries_in_a_streamed_block() {
    // Attribution opens the block, AttributionEnd closes it; entries created
    // in between carry the owner, the entry after the end does not, and the
    // run renders exactly one header row.
    let mut app = App::new("t");
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("the child says ".to_string()));
    app.apply(Update::AssistantDelta("hello".to_string()));
    app.apply(Update::AttributionEnd);
    app.apply(Update::AssistantDelta("parent resumes".to_string()));

    let entries = app.entries();
    assert_eq!(entries[0].owner, Some("[subagent:explorer]".to_string()));
    assert_eq!(entries[1].owner, None);

    let rendered = rendered(&app);
    assert!(
        rendered.contains("┆ [subagent:explorer]"),
        "missing owner header: {rendered}"
    );
    // Exactly one header for the whole run.
    assert_eq!(
        rendered.matches("┆ [subagent:explorer]").count(),
        1,
        "header repeated for the same owner: {rendered}"
    );
    assert!(rendered.contains("the child says hello"));
    assert!(rendered.contains("parent resumes"));
}

#[test]
fn attribution_applies_to_thinking_and_tool_entries() {
    let mut app = App::new("t");
    app.apply(Update::Attribution("[subagent:scout]".to_string()));
    app.apply(Update::ThinkingDelta("planning".to_string()));
    app.apply(Update::ToolCall {
        name: "read_file".to_string(),
        arguments: r#"{"path":"x"}"#.to_string(),
    });
    app.apply(Update::AttributionEnd);

    let entries = app.entries();
    assert_eq!(entries[0].owner, Some("[subagent:scout]".to_string()));
    assert_eq!(entries[1].owner, Some("[subagent:scout]".to_string()));
    // Tool entries share the run, so they render under the same single header.
    let rendered = rendered(&app);
    assert_eq!(
        rendered.matches("┆ [subagent:scout]").count(),
        1,
        "one header for the whole owned run: {rendered}"
    );
}

#[test]
fn two_owners_produce_two_headers_and_end_clears() {
    let mut app = App::new("t");
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("first block".to_string()));
    app.apply(Update::AttributionEnd);
    app.apply(Update::Attribution("[subagent:scout]".to_string()));
    app.apply(Update::AssistantDelta("second block".to_string()));
    app.apply(Update::AttributionEnd);

    let rendered = rendered(&app);
    assert_eq!(
        rendered.matches("┆ [subagent:explorer]").count(),
        1,
        "first owner header: {rendered}"
    );
    assert_eq!(
        rendered.matches("┆ [subagent:scout]").count(),
        1,
        "second owner header: {rendered}"
    );
    // No header appears between the blocks (the end cleared the owner, and
    // nothing new was attributed before the second Attribution).
    let explorer_pos = rendered.find("first block").unwrap();
    let scout_pos = rendered.find("second block").unwrap();
    assert!(explorer_pos < scout_pos, "blocks in order: {rendered}");
    // The header row comes immediately before its block's first entry.
    let header_pos = rendered.find("┆ [subagent:scout]").unwrap();
    assert!(
        header_pos < scout_pos,
        "header precedes its block: {rendered}"
    );
}

#[test]
fn same_owner_contiguous_run_shares_one_header() {
    // The same owner across an interruption does not repeat a header while it
    // stays contiguous; a different owner in between starts a new run.
    let mut app = App::new("t");
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("first part".to_string()));
    app.apply(Update::AttributionEnd);
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("second part".to_string()));
    app.apply(Update::AttributionEnd);

    let rendered = rendered(&app);
    // Consecutive entries with the same owner share one header, even across
    // an AttributionEnd that produced no entry between them.
    assert_eq!(
        rendered.matches("┆ [subagent:explorer]").count(),
        1,
        "contiguous same-owner run shares one header: {rendered}"
    );
}

#[test]
fn cached_layout_matches_uncached_with_owners() {
    let mut app = App::new("t");
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("the child answer here".to_string()));
    app.apply(Update::AttributionEnd);
    app.apply(Update::User("a follow-up".to_string()));
    app.apply(Update::Assistant("the parent answer here".to_string()));

    let show = app.shows_tool_output();
    let uncached = wrapped_lines(app.entries(), 40, show)
        .0
        .iter()
        .map(RenderedLine::text)
        .collect::<Vec<_>>();
    let cached = cached_wrapped_lines(app.entries_mut(), 40, show)
        .0
        .iter()
        .map(RenderedLine::text)
        .collect::<Vec<_>>();
    assert_eq!(cached, uncached, "cached layout drifted with owner headers");
}

#[test]
fn reset_clears_current_owner() {
    let mut app = App::new("t");
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("child output".to_string()));
    app.apply(Update::AttributionEnd);

    // A session switch must not carry the owner into the new session.
    app.reset("new session");
    app.apply(Update::Assistant("parent output".to_string()));

    assert_eq!(app.entries().last().unwrap().owner, None);
    assert_eq!(
        app.entries().iter().filter(|e| e.owner.is_some()).count(),
        0
    );
}

#[test]
fn owner_headers_keep_the_click_map_aligned() {
    // A header row is a rendered line like any other, so a click on it must
    // resolve to the entry it introduces rather than shifting every row below
    // by one (the transcript indexes `row_to_entry` by rendered line).
    let mut app = App::new("t");
    app.apply(Update::User("parent asks".to_string()));
    app.apply(Update::Attribution("[subagent:explorer]".to_string()));
    app.apply(Update::AssistantDelta("child says".to_string()));
    app.apply(Update::AttributionEnd);
    app.apply(Update::Attribution("[subagent:scout]".to_string()));
    app.apply(Update::AssistantDelta("scout says".to_string()));
    app.apply(Update::AttributionEnd);

    let (lines, entry_indices) = wrapped_lines(app.entries(), 40, false);
    assert_eq!(
        entry_indices.len(),
        lines.len(),
        "every rendered line needs an entry index"
    );
    for index in &entry_indices {
        assert!(
            *index < app.entries().len(),
            "index {index} is out of range"
        );
    }
    let header_row = lines
        .iter()
        .position(|line| line.text().contains("[subagent:scout]"))
        .expect("scout header is rendered");
    assert_eq!(
        entry_indices[header_row],
        entry_indices[header_row + 1],
        "the header row must map to the entry it introduces"
    );
    assert_eq!(
        app.entries()[entry_indices[header_row]].owner.as_deref(),
        Some("[subagent:scout]")
    );
}
