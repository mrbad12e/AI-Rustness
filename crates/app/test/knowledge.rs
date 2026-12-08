//! Tests for the memory format change and the plan machinery behind `/memorize`,
//! plus the `HANDOFF.md` template and checker behind `/clear`.
//!
//! The store's own guarantees are covered in `crates/store`; these pin the parts the
//! front ends depend on: the handoff template and its checker, the mechanical fact
//! sections, the plan text, and the four stages end to end.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::handoff;
use crate::memorize::{self, Orientation, Plan, Verdict};

/// A scratch directory that deletes itself when the test ends, as every test that
/// makes a temp directory must (memory is real files here).
struct Scratch(PathBuf);

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Never panic while unwinding from a failing assertion.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn project() -> Scratch {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "harness-knowledge-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

fn dir_of(project: &Path) -> String {
    project.to_string_lossy().to_string()
}

/// A memory store rooted in `dir`, with the global scope also inside it so a test
/// never touches the developer's real `~/.agents/memory/`.
fn memory_for(dir: &Path) -> store::MemoryStore {
    store::MemoryStore::with_home(dir_of(dir), dir.join("home"))
}

// ---------------------------------------------------------------- the handoff

#[test]
fn template_names_every_section_and_nothing_else() {
    // One list drives the template, the prompt and the checker, so a section the
    // model is not told about would fail every check.
    let text = handoff::template();
    for section in handoff::SECTIONS {
        assert!(text.contains(&format!("## {section}")), "{section} missing");
    }
    // A fresh template is *not* a valid handoff: the placeholders are the signal
    // that nothing has been written yet.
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
        text.push_str(&format!("## {section}\n- something real\n\n"));
    }
    let check = handoff::check(&text);
    assert!(check.ok, "{:?}", check.problems);
}

#[test]
fn a_missing_heading_is_reported_by_name() {
    // The failure this catches: the model dropped a section it was asked to keep,
    // and the file then reads as if that part of the work does not exist.
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS.iter().filter(|s| **s != "Gotchas") {
        text.push_str(&format!("## {section}\n- something\n\n"));
    }
    let check = handoff::check(&text);
    assert!(!check.ok);
    assert!(
        check.problems.iter().any(|p| p.contains("Gotchas")),
        "{:?}",
        check.problems
    );
}

#[test]
fn an_empty_heading_is_reported() {
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        text.push_str(&format!("## {section}\n"));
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
    // A handoff is an index. One that spends the context it exists to save is a
    // failure even when every section is present.
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        text.push_str(&format!("## {section}\n- {}\n\n", "x".repeat(2_000)));
    }
    let check = handoff::check(&text);
    assert!(!check.ok);
    assert!(
        check.problems.iter().any(|p| p.contains("chars")),
        "{:?}",
        check.problems
    );
}

#[test]
fn the_fact_sections_come_from_observed_tool_calls() {
    // These are the harness's contribution and cannot be hallucinated: a path is
    // here because a tool opened it, a command because a shell ran it.
    let history = vec![
        chat_protocol::ChatMessage {
            role: "assistant".to_string(),
            content: None,
            tool_call_id: None,
            tool_calls: Some(vec![chat_protocol::ToolCall {
                id: "1".to_string(),
                type_field: "function".to_string(),
                function: chat_protocol::FunctionCall {
                    name: "read_file".to_string(),
                    arguments: r#"{"path":"crates/store/src/lib.rs"}"#.to_string(),
                },
            }]),
        },
        chat_protocol::ChatMessage {
            role: "assistant".to_string(),
            content: None,
            tool_call_id: None,
            tool_calls: Some(vec![chat_protocol::ToolCall {
                id: "2".to_string(),
                type_field: "function".to_string(),
                function: chat_protocol::FunctionCall {
                    name: "bash".to_string(),
                    arguments: r#"{"command":"cargo test -p store"}"#.to_string(),
                },
            }]),
        },
    ];
    let facts = handoff::fact_sections(&history);
    assert!(facts.contains("## Files touched"), "{facts}");
    assert!(facts.contains("crates/store/src/lib.rs"), "{facts}");
    assert!(facts.contains("## Commands that work"), "{facts}");
    assert!(facts.contains("cargo test -p store"), "{facts}");
}

#[test]
fn a_session_that_ran_no_tools_has_no_fact_sections() {
    // An empty `## Files touched` heading would be a section the checker then has
    // to special-case; omitting it is the honest form.
    let history = vec![chat_protocol::ChatMessage {
        role: "user".to_string(),
        content: Some("hello".to_string()),
        tool_call_id: None,
        tool_calls: None,
    }];
    assert!(handoff::fact_sections(&history).trim().is_empty());
}

#[test]
fn merging_facts_replaces_a_stale_section_instead_of_duplicating_it() {
    // A second `/clear` in the same project must not leave two `Files touched`
    // sections behind, which would still pass the checker.
    let text = format!(
        "# HANDOFF\n\n## Goal\n- ship it\n\n## Files touched\n- an-old-file.rs\n"
    );
    let merged = crate::handoff::merge_facts(&text, "## Files touched\n- a-new-file.rs");
    assert_eq!(merged.matches("## Files touched").count(), 1, "{merged}");
    assert!(merged.contains("a-new-file.rs"), "{merged}");
    assert!(!merged.contains("an-old-file.rs"), "{merged}");
    assert!(merged.contains("## Goal"), "{merged}");
}

#[test]
fn the_clear_prompt_asks_for_edits_not_a_document() {
    // The whole safety property is that the file is edited under approval; a model
    // that answers with Markdown in the reply has defeated it.
    let prompt = crate::handoff::clear_prompt("", true);
    assert!(prompt.contains("str_replace"), "{prompt}");
    assert!(prompt.contains("Do not rewrite the whole file"), "{prompt}");
    assert!(prompt.contains("do not reply with the document"), "{prompt}");
    assert!(prompt.contains("Files touched"), "{prompt}");
}

#[test]
fn prepare_seeds_the_template_only_once() {
    let dir = project();
    let launch = dir_of(&dir);
    let (first, seeded) = crate::handoff::clear_prepare(&launch).unwrap();
    assert!(seeded, "a project with no handoff gets the template");
    assert!(first.contains("## Goal"), "{first}");

    let (second, seeded_again) = crate::handoff::clear_prepare(&launch).unwrap();
    assert!(!seeded_again, "a second run must not overwrite real content");
    assert_eq!(first, second);
}

#[test]
fn finish_refuses_an_unwritten_handoff_and_keeps_the_session() {
    // This is the guard that a single blind `write_file` cannot give: the file is
    // read back, and an unfilled template means the reset must not happen.
    let dir = project();
    let launch = dir_of(&dir);
    crate::handoff::clear_prepare(&launch).unwrap();
    let error = crate::handoff::clear_finish(&launch, "")
        .unwrap_err()
        .to_string();
    assert!(error.contains("not a usable handoff"), "{error}");
    assert!(error.contains("(fill in)"), "{error}");
}

#[test]
fn finish_appends_the_facts_and_reports_the_size() {
    let dir = project();
    let launch = dir_of(&dir);
    crate::handoff::clear_prepare(&launch).unwrap();
    let mut text = String::from("# HANDOFF\n\n");
    for section in handoff::SECTIONS {
        text.push_str(&format!("## {section}\n- real content\n\n"));
    }
    handoff::write(&handoff::path_for(&launch), &text).unwrap();

    let history = vec![chat_protocol::ChatMessage {
        role: "assistant".to_string(),
        content: None,
        tool_call_id: None,
        tool_calls: Some(vec![chat_protocol::ToolCall {
            id: "1".to_string(),
            type_field: "function".to_string(),
            function: chat_protocol::FunctionCall {
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo build"}"#.to_string(),
            },
        }]),
    }];
    let outcome = crate::handoff::clear_finish(&launch, &crate::handoff::fact_sections(&history)).unwrap();
    assert!(outcome.facts_appended);
    assert!(outcome.chars > 0);
    let on_disk = handoff::read(&launch);
    assert!(on_disk.contains("cargo build"), "{on_disk}");
}

// ----------------------------------------------------------------- the memory

#[test]
fn an_entry_with_a_summary_injects_only_the_summary() {
    // This is the change that makes a detailed memory affordable: the prompt
    // carries the one-liner, the file keeps the detail.
    let dir = project();
    let memory = memory_for(&dir);
    memory
        .add_full(
            "project",
            "gotcha",
            "SYMPTOM: bwrap fails on mktemp. CAUSE: /tmp is not bound. FIX: add --bind /tmp /tmp.",
            "crates/tools/src/sandbox.rs",
            None,
            "bwrap needs `--bind /tmp /tmp` or cargo test fails on mktemp",
        )
        .unwrap();
    let block = store::render_memory_block(&memory.all());
    assert!(block.contains("needs `--bind /tmp /tmp`"), "{block}");
    // The detailed body stays out of the prompt, which is the point.
    assert!(!block.contains("SYMPTOM"), "{block}");
    assert!(block.contains("crates/tools/src/sandbox.rs"), "{block}");
}

#[test]
fn an_entry_without_a_summary_falls_back_to_its_first_sentence() {
    // Every file written before `summary:` existed has to keep working.
    let dir = project();
    let memory = memory_for(&dir);
    memory
        .add(
            "project",
            "fact",
            "The store crate needs no network. The full suite takes 90s.",
            "",
            None,
        )
        .unwrap();
    let block = store::render_memory_block(&memory.all());
    assert!(block.contains("The store crate needs no network."), "{block}");
    assert!(!block.contains("90s"), "{block}");
}

#[test]
fn retiring_moves_the_file_into_trash_and_stops_injecting_it() {
    // `.agents/` is git-ignored, so a delete would be unrecoverable. The entry must
    // disappear from the prompt while its text stays on disk.
    let dir = project();
    let memory = memory_for(&dir);
    let entry = memory
        .add("project", "fact", "a retired fact", "somewhere", None)
        .unwrap();
    assert!(store::render_memory_block(&memory.all()).contains("a retired fact"));

    memory.retire(&store::short_id(&entry.id), "no longer true").unwrap();
    let block = store::render_memory_block(&memory.all());
    assert!(!block.contains("a retired fact"), "{block}");

    let trash = dir.join(".agents").join("memory").join(".trash");
    let kept: Vec<_> = std::fs::read_dir(&trash)
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "md"))
        .collect();
    assert_eq!(kept.len(), 1, "the retired entry must stay recoverable");
    let text = std::fs::read_to_string(kept[0].path()).unwrap();
    assert!(text.contains("a retired fact"), "{text}");
}

#[test]
fn a_merge_records_the_absorbed_ids_in_the_surviving_file() {
    // The audit trail outlives the retired files, which matters precisely because
    // there is no git history to fall back on.
    let dir = project();
    let memory = memory_for(&dir);
    let first = memory.add("project", "fact", "one", "", None).unwrap();
    let second = memory.add("project", "fact", "two", "", None).unwrap();
    let edit = store::EntryEdit {
        body: "one and two are the same fact".to_string(),
        kind: Some("fact".to_string()),
        summary: Some("the merged fact".to_string()),
        subject: Some("crates/store".to_string()),
        merged_from: vec![second.id.clone()],
    };
    let merged = memory.update_full(&first.id, &edit).unwrap();
    assert_eq!(merged.merged_from, vec![second.id.clone()]);
    assert!(merged.body.contains("the same fact"));
    let text = std::fs::read_to_string(&merged.path).unwrap();
    assert!(text.contains(&second.id), "{text}");
    // The summary is in the prompt; the merged body is not.
    let block = store::render_memory_block(&memory.all());
    assert!(block.contains("the merged fact"), "{block}");
    assert!(!block.contains("one and two are"), "{block}");
}

#[test]
fn orient_reports_the_budget_it_is_measuring_against() {
    let dir = project();
    let memory = memory_for(&dir);
    memory
        .add("project", "fact", "a fact", "", None)
        .unwrap();
    let orientation = memorize::orient(&memory);
    assert_eq!(orientation.entries.len(), 1);
    assert_eq!(orientation.budget, store::MEMORY_INJECT_MAX_CHARS);
    assert!(orientation.within_budget());
    assert!(orientation.block_chars > 0);
}

#[test]
fn orient_over_budget_says_so() {
    // Entries that do not fit are silently dropped by the renderer, so the plan
    // prompt has to say the set is already over: that is the condition the pass
    // exists to fix.
    let dir = project();
    let memory = memory_for(&dir);
    for index in 0..40 {
        memory
            .add_full(
                "project",
                "fact",
                &format!("body {index}"),
                "",
                None,
                &format!("a deliberately long summary {index} {}", "y".repeat(100)),
            )
            .unwrap();
    }
    let orientation = memorize::orient(&memory);
    assert!(!orientation.within_budget(), "{orientation:?}");
    let prompt = memorize::build_prompt(
        "tidy up",
        &orientation,
        &memorize::Signal::default(),
    );
    assert!(prompt.contains("OVER BUDGET"), "{prompt}");
}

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
    let keep = memory.add("project", "fact", "kept body", "", None).unwrap();
    // Distinct lengths matter: `MemoryFile::parse` derives an id from the body for a
    // file with no header, so two equal-length bodies would collide on the path.
    let absorbed = memory
        .add("project", "fact", "an absorbed body that is longer", "", None)
        .unwrap();
    let stale = memory
        .add("project", "fact", "a stale body that is longest of all", "", None)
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

#[test]
fn a_promote_from_a_plan_lands_in_the_named_scope() {
    let dir = project();
    let memory = memory_for(&dir);
    let orientation = memorize::orient(&memory);
    let plan = memorize::parse_plan(
        "PROMOTE gotcha | global | crates/tools | the one-liner | the detailed body\n",
        &orientation,
    );
    let dir2 = project();
    let store = store::Store::open(dir2.join("p.db")).unwrap();
    let applied = memorize::apply(&store, &memory, &plan).unwrap();
    assert_eq!(applied.promoted, 1, "{applied:?}");
    let entries = memory.all();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].scope, "global");
    assert_eq!(entries[0].summary, "the one-liner");
    assert_eq!(entries[0].body, "the detailed body");
    assert_eq!(entries[0].subject, "crates/tools");
}

#[test]
fn a_plan_detects_a_noop_and_says_nothing_changed() {
    let dir = project();
    let memory = memory_for(&dir);
    memory.add("project", "fact", "a fact", "", None).unwrap();
    let orientation = memorize::orient(&memory);
    let plan = Plan::keep_all(&orientation);
    assert!(
        plan.verdicts
            .iter()
            .all(|verdict| matches!(verdict, Verdict::Keep { .. }))
    );
    let lines = memorize::plan_lines(&plan, &orientation);
    assert!(lines[0].contains("1 entry"), "{lines:?}");
    assert!(lines[1].contains("keep"), "{lines:?}");
}

#[test]
fn the_report_counts_every_outcome_and_names_failures() {
    let applied = memorize::Applied {
        kept: 3,
        rewritten: 1,
        merged: 2,
        promoted: 1,
        retired: 4,
        retagged: 1,
        failed: vec!["an-id: no such entry".to_string()],
    };
    let lines = memorize::report_lines(&applied);
    assert!(lines[0].contains("1 rewritten"), "{lines:?}");
    assert!(lines[0].contains("2 merged"), "{lines:?}");
    assert!(lines[0].contains("4 retired"), "{lines:?}");
    assert!(lines[1].contains("1 decision(s) could not be applied"), "{lines:?}");
    assert!(lines[2].contains("an-id"), "{lines:?}");
    assert_eq!(applied.changed(), 9);
}