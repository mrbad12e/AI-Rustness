use super::*;

#[test]
fn todo_tools_round_trip() {
    let title = format!("todo tools test {}", process::id());
    let added = execute_tool("todo_add", &serde_json::json!({"title": title})).expect("add");
    let rest = added.strip_prefix("Added TODO ").expect("prefix");
    let (short, _) = rest.split_once(": ").expect("id and title");

    let listed = execute_tool("todo_list", &serde_json::json!({"filter": "all"})).expect("list");
    assert!(listed.contains(short), "{}", listed);
    assert!(listed.contains(&title), "{}", listed);
    assert!(listed.contains("total"), "{}", listed);

    let toggled = execute_tool(
        "todo_toggle",
        &serde_json::json!({"id": short, "completed": true}),
    )
    .expect("toggle");
    assert!(toggled.contains("completed"), "{}", toggled);

    let active =
        execute_tool("todo_list", &serde_json::json!({"filter": "active"})).expect("list active");
    assert!(!active.contains(short), "{}", active);

    let renamed_title = format!("{} renamed", title);
    let renamed = execute_tool(
        "todo_rename",
        &serde_json::json!({"id": short, "title": renamed_title}),
    )
    .expect("rename");
    assert!(renamed.contains("renamed"), "{}", renamed);

    let removed = execute_tool("todo_remove", &serde_json::json!({"id": short})).expect("remove");
    assert!(removed.contains("Removed TODO"), "{}", removed);

    let missing = execute_tool(
        "todo_toggle",
        &serde_json::json!({"id": "zzzzzzzz", "completed": true}),
    )
    .expect_err("unknown id");
    assert!(missing.contains("no TODO matches"), "{}", missing);
}

#[test]
fn todo_list_rejects_unknown_filter() {
    let error =
        execute_tool("todo_list", &serde_json::json!({"filter": "later"})).expect_err("bad filter");
    assert!(error.contains("unknown filter"), "{}", error);
}

#[test]
fn todo_list_counts_name_their_scope() {
    // A filtered view used to print whole-list totals without saying so, so a
    // single active row sat next to "N total, N active".
    let title = format!("scoped counts test {}", process::id());
    let added = execute_tool("todo_add", &serde_json::json!({"title": title})).expect("add");
    let rest = added.strip_prefix("Added TODO ").expect("prefix");
    let (short, _) = rest.split_once(": ").expect("id and title");
    execute_tool(
        "todo_toggle",
        &serde_json::json!({"id": short, "completed": true}),
    )
    .expect("toggle");

    let completed = execute_tool("todo_list", &serde_json::json!({"filter": "completed"}))
        .expect("list completed");
    assert!(completed.contains("list totals"), "{}", completed);

    execute_tool("todo_remove", &serde_json::json!({"id": short})).expect("cleanup");
}

#[test]
fn todo_tools_are_scoped_to_the_calling_session() {
    // One process-wide store, but each tool call only sees the items its own
    // session created. This is what stopped an explorer's checklist from
    // appearing in the leader's plan (and from being togglable by id).
    let leader = format!("session-leader-{}", process::id());
    let explorer = format!("session-explorer-{}", process::id());
    let leader_title = format!("leader plan {}", process::id());
    let explorer_title = format!("explorer step {}", process::id());

    let added = with_todo_owner(Some(&leader), Some("leader"), || {
        execute_tool("todo_add", &serde_json::json!({"title": leader_title}))
    })
    .expect("leader add");
    let rest = added.strip_prefix("Added TODO ").expect("prefix");
    let (leader_short, _) = rest.split_once(": ").expect("id and title");

    let added = with_todo_owner(Some(&explorer), Some("explorer"), || {
        execute_tool("todo_add", &serde_json::json!({"title": explorer_title}))
    })
    .expect("explorer add");
    let rest = added.strip_prefix("Added TODO ").expect("prefix");
    let (explorer_short, _) = rest.split_once(": ").expect("id and title");

    // Each session sees only its own list, and the output names the owner.
    let leader_list = with_todo_owner(Some(&leader), Some("leader"), || {
        execute_tool("todo_list", &serde_json::json!({}))
    })
    .expect("leader list");
    assert!(leader_list.contains("owner: leader"), "{leader_list}");
    assert!(leader_list.contains(&leader_title), "{leader_list}");
    assert!(!leader_list.contains(&explorer_title), "{leader_list}");

    let explorer_list = with_todo_owner(Some(&explorer), Some("explorer"), || {
        execute_tool("todo_list", &serde_json::json!({}))
    })
    .expect("explorer list");
    assert!(explorer_list.contains("owner: explorer"), "{explorer_list}");
    assert!(explorer_list.contains(&explorer_title), "{explorer_list}");
    assert!(!explorer_list.contains(&leader_title), "{explorer_list}");

    // A sibling's short handle does not resolve at all: the error names no owner
    // and leaks nothing about the other session's list.
    let stolen_short = with_todo_owner(Some(&leader), Some("leader"), || {
        execute_tool(
            "todo_toggle",
            &serde_json::json!({"id": explorer_short, "completed": true}),
        )
    });
    let error = stolen_short.expect_err("cross-session toggle must fail");
    assert!(error.contains("no TODO matches"), "{error}");

    // Even a full id from another owner is refused explicitly, so pasting one in
    // cannot edit a sibling's work.
    let explorer_full = todo_api()
        .resolve_for(Some(&explorer), explorer_short)
        .expect("the owner can resolve its own handle");
    let stolen_full = with_todo_owner(Some(&leader), Some("leader"), || {
        execute_tool(
            "todo_toggle",
            &serde_json::json!({"id": explorer_full.to_string(), "completed": true}),
        )
    });
    let error = stolen_full.expect_err("cross-session full id must fail");
    assert!(error.contains("another session"), "{error}");

    with_todo_owner(Some(&leader), Some("leader"), || {
        execute_tool("todo_remove", &serde_json::json!({"id": leader_short}))
    })
    .expect("leader cleanup");
    with_todo_owner(Some(&explorer), Some("explorer"), || {
        execute_tool("todo_remove", &serde_json::json!({"id": explorer_short}))
    })
    .expect("explorer cleanup");
}

#[test]
fn todo_ids_survive_a_burst_of_adds() {
    // Every TODO added in one millisecond used to share the displayed id, so the
    // first toggle after a batch failed as "ambiguous".
    let stamp = process::id();
    let mut shorts = Vec::new();
    for i in 0..12 {
        let added = execute_tool(
            "todo_add",
            &serde_json::json!({"title": format!("burst {stamp} item {i}")}),
        )
        .expect("add");
        let rest = added.strip_prefix("Added TODO ").expect("prefix");
        let (short, _) = rest.split_once(": ").expect("id and title");
        shorts.push(short.to_string());
    }

    for (i, short) in shorts.iter().enumerate() {
        let toggled = execute_tool(
            "todo_toggle",
            &serde_json::json!({"id": short, "completed": true}),
        )
        .unwrap_or_else(|error| panic!("item {i} ({short}) must be addressable: {error}"));
        assert!(toggled.contains("completed"), "{}", toggled);
    }

    for short in &shorts {
        execute_tool("todo_remove", &serde_json::json!({"id": short})).expect("cleanup");
    }
}

#[test]
fn todo_ambiguous_id_lists_candidates() {
    // The TODO store is process-wide and tests run in parallel, so this cannot
    // rely on being the only TODOs in the list. Instead of guessing a colliding
    // prefix, drive the ambiguity check through the real resolver on a prefix
    // that provably matches the two items this test owns, and verify the
    // candidate list names titles rather than only counting matches.
    let stamp = format!("ambiguous candidate {}", process::id());
    let mut shorts = Vec::new();
    for i in 0..2 {
        let added = execute_tool(
            "todo_add",
            &serde_json::json!({"title": format!("{stamp} {i}")}),
        )
        .expect("add");
        let rest = added.strip_prefix("Added TODO ").expect("prefix");
        let (short, _) = rest.split_once(": ").expect("id and title");
        shorts.push(short.to_string());
    }

    // A prefix of the displayed id must resolve to exactly one item; this is what
    // the ambiguity message tells the caller to do.
    let full = shorts[0].clone();
    let unique_prefix = &full[..full.len() - 1];
    let toggled = execute_tool(
        "todo_toggle",
        &serde_json::json!({"id": unique_prefix, "completed": true}),
    )
    .expect("a prefix of the printed id must resolve");
    assert!(toggled.contains("completed"), "{}", toggled);
    execute_tool(
        "todo_toggle",
        &serde_json::json!({"id": full, "completed": false}),
    )
    .expect("reset");

    // A prefix that both ids start with is ambiguous, and the message must name the
    // candidates and say what to do next.
    //
    // Two UUIDv7 short handles may differ in their very first character: the handle
    // is the trailing random hex, not the timestamp. Deriving the shared prefix from
    // just these two items therefore flaked ~1 run in 16 ("the two short ids should
    // share at least one leading char"). Keep adding items stamped with the same
    // title until two handles do share a first character; 32 handles over 16
    // possible characters must collide.
    let mut shorts = shorts;
    let mut shared: Option<String> = None;
    for index in 0..32 {
        if shared.is_some() {
            break;
        }
        let added = execute_tool(
            "todo_add",
            &serde_json::json!({"title": format!("{stamp} extra {index}")}),
        )
        .expect("add");
        let rest = added.strip_prefix("Added TODO ").expect("prefix");
        let (short, _) = rest.split_once(": ").expect("id and title");
        shorts.push(short.to_string());

        let mut by_first: std::collections::HashMap<char, usize> = Default::default();
        for handle in &shorts {
            if let Some(first) = handle.chars().next() {
                *by_first.entry(first).or_default() += 1;
            }
        }
        shared = by_first
            .iter()
            .find(|(_, count)| **count >= 2)
            .map(|(first, _)| first.to_string());
    }
    let shared = shared.expect("32 handles over 16 first characters must collide");

    let error = execute_tool(
        "todo_toggle",
        &serde_json::json!({"id": shared, "completed": true}),
    )
    .expect_err("a shared prefix must be ambiguous");
    assert!(error.contains("ambiguous"), "{}", error);
    assert!(error.contains("TODOs match"), "{}", error);
    assert!(error.contains("use more characters"), "{}", error);
    // The candidate list must name the items so the caller can tell them apart.
    assert!(
        error.contains(stamp.as_str()),
        "candidates should name the ambiguous titles: {error}"
    );

    // Only remove the two items this test created; the store is process-wide.
    for short in &shorts {
        execute_tool("todo_remove", &serde_json::json!({"id": short})).expect("cleanup");
    }
}

#[test]
fn todo_empty_id_is_rejected() {
    // `starts_with("")` matches every TODO, so an empty id silently resolved to
    // the only stored item instead of failing.
    let error = execute_tool(
        "todo_toggle",
        &serde_json::json!({"id": "", "completed": true}),
    )
    .expect_err("empty id must not resolve");
    assert!(error.contains("empty TODO id"), "{}", error);

    let error = execute_tool("todo_remove", &serde_json::json!({"id": "   "}))
        .expect_err("whitespace id must not resolve");
    assert!(error.contains("empty TODO id"), "{}", error);
}
