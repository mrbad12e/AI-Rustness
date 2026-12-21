use super::*;

#[test]
fn the_plan_parser_reads_every_verb_and_ignores_malformed_lines() {
    let dir = project();
    let memory = memory_for(&dir);
    let first = memory.add("project", "fact", "one", "", None).unwrap();
    let second = memory.add("project", "fact", "two", "", None).unwrap();
    let orientation = memorize::orient(&memory);
    let reply = format!(
        "Here is my plan:\n\
         KEEP {}\n\
         RETIRE {} | covered elsewhere\n\
         MERGE nope,nada | fact | s | b\n",
        first.id, second.id
    );
    let plan = memorize::parse_plan(&reply, &orientation);
    // The malformed MERGE names no real entry, so it is dropped rather than guessed.
    assert_eq!(plan.verdicts.len(), 2, "{:?}", plan.verdicts);
    assert!(matches!(&plan.verdicts[0], Verdict::Keep { id } if id == &first.id));
    assert!(matches!(&plan.verdicts[1], Verdict::Retire { id, .. } if id == &second.id));
}

#[test]
fn a_reply_with_no_decisions_is_an_error_not_a_quiet_no_op() {
    // A garbled reply that looked like "nothing to do" would be indistinguishable
    // from a healthy set, and the user asked for a change.
    let orientation = Orientation {
        entries: Vec::new(),
        block_chars: 0,
        budget: store::MEMORY_INJECT_MAX_CHARS,
        unreadable: Vec::new(),
    };
    let plan = memorize::parse_plan("I think your memory is fine!", &orientation);
    assert!(plan.is_empty(), "{:?}", plan.verdicts);
}

#[test]
fn applying_a_plan_rewrites_merges_and_retires() {
    // End to end through the real files, because that is where the invariants live.
    let dir = project();
    let memory = memory_for(&dir);
    let keep = memory
        .add("project", "fact", "kept body", "", None)
        .unwrap();
    // Distinct lengths matter: `MemoryFile::parse` derives an id from the body for a
    // file with no header, so two equal-length bodies would collide on the path.
    let absorbed = memory
        .add(
            "project",
            "fact",
            "an absorbed body that is longer",
            "",
            None,
        )
        .unwrap();
    let stale = memory
        .add(
            "project",
            "fact",
            "a stale body that is longest of all",
            "",
            None,
        )
        .unwrap();
    let orientation = memorize::orient(&memory);
    // No `KEEP` for `keep`: a `MERGE` that starts from an entry already decided
    // would be skipped by the one-verdict-per-entry rule, which is what stops one
    // pass from producing two conflicting writes.
    let reply = format!(
        "MERGE {},{} | fact | crates/store | merged summary | merged body\n\
         RETIRE {} | no longer true\n",
        keep.id, absorbed.id, stale.id
    );
    let plan = memorize::parse_plan(&reply, &orientation);
    assert_eq!(plan.verdicts.len(), 2, "{:?}", plan.verdicts);

    let dir2 = project();
    let store = store::Store::open(dir2.join("p.db")).unwrap();
    let applied = memorize::apply(&store, &memory, &plan).unwrap();
    assert_eq!(applied.merged, 1, "{applied:?}");
    // One retired by the merge, one by the RETIRE line.
    assert_eq!(applied.retired, 2, "{applied:?}");
    assert!(applied.failed.is_empty(), "{applied:?}");

    let live = memory.all();
    assert_eq!(live.len(), 1, "{live:?}");
    assert!(live[0].body.contains("merged body"));
    assert_eq!(live[0].merged_from, vec![absorbed.id.clone()]);
    assert_eq!(live[0].summary, "merged summary");
}
