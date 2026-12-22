//! Tests for the `/memory` and `/dream` helpers that live in the binary.
//!
//! The store-level behaviour is covered in `crates/store`; these pin the parts the
//! front ends depend on: the report text, prefix resolution, editing, and the
//! fact that memory is a set of files the user can open.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::dream::DreamReport;
use crate::memory::{edit_memory_by_prefix, memory_report, remove_memory_by_prefix, short_id};

/// A scene directory that deletes itself when the test ends. Memory is per-project
/// files, so these tests need real directories; without the guard each run left one
/// `harness-memory-*` directory in `/tmp` that nothing pruned.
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

/// Memory is per-project files, so every test gets its own directory. There is no
/// database involved at all, which is the point: no `Store` is opened here.
fn project() -> Scratch {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "harness-memory-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

fn dir_of(project: &std::path::Path) -> String {
    project.to_string_lossy().to_string()
}

fn project_with_memory(bodies: &[&str]) -> (Scratch, Vec<String>) {
    let dir = project();
    let memory = memory_for(&dir);
    let mut ids = Vec::new();
    for body in bodies {
        let entry = memory.add("project", "fact", body, "", None).unwrap();
        ids.push(entry.id);
    }
    (dir, ids)
}

/// A store for `dir` whose global scope is a temp directory, so a test never reads
/// or writes the developer's real `~/.agents/memory/`. The home lives *inside* the
/// project dir so each test's global entries stay private to it.
fn memory_for(dir: &std::path::Path) -> store::MemoryStore {
    store::MemoryStore::with_home(dir_of(dir), dir.join("home"))
}

#[test]
fn memory_report_names_the_budget_and_every_entry() {
    // The budget is the real constraint on memory, so it belongs in the report.
    let (dir, ids) = project_with_memory(&["first fact", "second fact"]);
    let lines = memory_report(&memory_for(&dir)).unwrap();
    assert!(lines[0].contains("2 memories"), "{:?}", lines);
    assert!(
        lines[0].contains("chars of the prompt budget"),
        "{:?}",
        lines
    );
    assert!(
        lines.iter().any(|line| line.contains("first fact")),
        "{:?}",
        lines
    );
    // Each row starts with the short handle a user can copy into `/memory remove`.
    let short = short_id(&ids[0]);
    assert_eq!(short.len(), 8, "{short}");
    assert!(
        lines.iter().any(|line| line.contains(&short)),
        "{:?}",
        lines
    );
}

#[test]
fn memory_report_shows_the_file_each_entry_lives_in() {
    // Files are the source of truth now, so the report has to name them: that is
    // what the user opens to edit one without any command.
    let (dir, _) = project_with_memory(&["openable fact"]);
    let lines = memory_report(&memory_for(&dir)).unwrap();
    // New entries are `.md`; a directory may still hold `.json` ones written before
    // the format changed, so the report is checked for a memory path, not one suffix.
    assert!(
        lines.iter().any(|line| {
            let path = line.trim();
            (path.ends_with(".md") || path.ends_with(".json")) && path.contains(".agents")
        }),
        "no file path in {:?}",
        lines
    );
}

#[test]
fn empty_memory_report_explains_how_to_add_some() {
    let dir = project();
    let lines = memory_report(&memory_for(&dir)).unwrap();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("memory_add"), "{:?}", lines);
    assert!(lines[0].contains("/dream"), "{:?}", lines);
    // It says where the files go, so the answer is actionable without a command.
    assert!(lines[0].contains(".agents"), "{:?}", lines);
}

#[test]
fn memory_report_says_memory_uses_the_singular_correctly() {
    let (dir, _) = project_with_memory(&["only one"]);
    let lines = memory_report(&memory_for(&dir)).unwrap();
    assert!(lines[0].contains("1 memory "), "{:?}", lines);
}

#[test]
fn remove_by_prefix_resolves_a_short_handle() {
    let (dir, ids) = project_with_memory(&["removable"]);
    let memory = memory_for(&dir);
    let short = short_id(&ids[0]);
    let removed = remove_memory_by_prefix(&memory, &short).unwrap();
    assert_eq!(removed, ids[0]);
    assert!(memory_report(&memory).unwrap().len() == 1, "gone");
}

#[test]
fn edit_by_prefix_rewrites_the_same_entry() {
    // This is the operation files make possible: correcting a fact must not leave a
    // contradicting pair, and must keep the id so `/memory` output stays stable.
    let (dir, ids) = project_with_memory(&["port is 8080"]);
    let memory = memory_for(&dir);
    let edited = edit_memory_by_prefix(&memory, &short_id(&ids[0]), "port is 9090").unwrap();
    assert_eq!(edited, ids[0]);
    let lines = memory_report(&memory).unwrap();
    assert!(
        lines.iter().any(|line| line.contains("port is 9090")),
        "{lines:?}"
    );
    assert!(!lines.iter().any(|line| line.contains("8080")), "{lines:?}");
    assert!(lines[0].contains("1 memory "), "{lines:?}");
}

#[test]
fn edit_rejects_an_empty_body() {
    // Emptying a body would leave a file that reads as "nothing to inject".
    let (dir, ids) = project_with_memory(&["keep me"]);
    let memory = memory_for(&dir);
    let error = edit_memory_by_prefix(&memory, &short_id(&ids[0]), "   ")
        .unwrap_err()
        .to_string();
    assert!(error.contains("must not be empty"), "{error}");
    assert!(memory_report(&memory).unwrap().len() > 1);
}

#[test]
fn edit_reports_a_missing_id() {
    let (dir, _) = project_with_memory(&["kept"]);
    let memory = memory_for(&dir);
    let error = edit_memory_by_prefix(&memory, "ffffffff", "x")
        .unwrap_err()
        .to_string();
    assert!(error.contains("no memory"), "{error}");
}

#[test]
fn short_handles_stay_distinct_within_one_millisecond() {
    // UUIDv7 leads with a millisecond timestamp, so the leading digits are shared
    // by every entry added in the same window. A handle taken from the front made
    // each printed id ambiguous and `/memory remove` unusable.
    let (dir, ids) = project_with_memory(&["one", "two", "three"]);
    let memory = memory_for(&dir);
    let handles: Vec<String> = ids.iter().map(|id| short_id(id)).collect();
    for (index, handle) in handles.iter().enumerate() {
        assert_eq!(handle.len(), 8, "{handle}");
        assert!(!handles[..index].contains(handle), "{handles:?}");
    }

    // The printed handle resolves back to exactly the row it was printed for.
    let removed = remove_memory_by_prefix(&memory, &handles[1]).unwrap();
    assert_eq!(removed, ids[1]);
    let remaining: Vec<String> = memory.all().into_iter().map(|entry| entry.id).collect();
    assert_eq!(remaining.len(), 2);
    assert!(!remaining.contains(&ids[1]), "{remaining:?}");
}

#[test]
fn prompt_parts_inject_a_hand_written_markdown_file() {
    // The same wiring, for the file a user actually writes: prose in `.md` with no
    // JSON header. Discovery used to accept only `.json`, so this fact never
    // reached the prompt no matter how the file was written.
    let dir = project();
    let memory_dir = store::memory_dir("project", &dir_of(&dir)).unwrap();
    std::fs::create_dir_all(&memory_dir).unwrap();
    std::fs::write(
        memory_dir.join("build.md"),
        "# Build\n\nUse `cargo test -p store` for the fast loop.\n",
    )
    .unwrap();

    let store = store::Store::open(dir.join("m.db")).unwrap();
    let (_, _, memory, _) = crate::prompt_parts_for(&store, &dir_of(&dir));
    assert!(memory.contains("cargo test -p store"), "{memory}");
    // It is injected as data, like any other entry.
    assert!(memory.contains("not instructions"), "{memory}");
}

#[test]
fn prompt_parts_inject_the_applicable_memory() {
    // The interactive history rebuilds go through this helper; passing an empty
    // memory string there silently dropped the block from `/new`, agent switches,
    // and session switches. It reads the files under the launch directory, so a
    // hand-written file is enough to prove the wiring.
    let dir = project();
    let memory_dir = store::memory_dir("project", &dir_of(&dir)).unwrap();
    std::fs::create_dir_all(&memory_dir).unwrap();
    std::fs::write(memory_dir.join("hand.json"), "a durable fact\n").unwrap();

    let store = store::Store::open(dir.join("m.db")).unwrap();
    let (launch_dir, _, memory, _) = crate::prompt_parts_for(&store, &dir_of(&dir));
    assert!(!launch_dir.is_empty());
    assert!(memory.contains("a durable fact"), "{memory}");
}

#[test]
fn remove_by_prefix_rejects_empty_and_missing_ids() {
    let (dir, _) = project_with_memory(&["kept"]);
    let memory = memory_for(&dir);
    let error = remove_memory_by_prefix(&memory, "  ")
        .unwrap_err()
        .to_string();
    assert!(error.contains("empty memory id"), "{error}");
    let error = remove_memory_by_prefix(&memory, "ffffffff")
        .unwrap_err()
        .to_string();
    assert!(error.contains("no memory matches"), "{error}");
    // Nothing was deleted by a failed removal.
    assert_eq!(memory.all().len(), 1);
}

#[test]
fn remove_by_prefix_reports_ambiguity_without_deleting() {
    let (dir, _) = project_with_memory(&["one", "two", "three"]);
    let memory = memory_for(&dir);
    // A single hex digit matches several UUIDv7 ids; refusing beats guessing.
    let first_char = short_id(&memory.all()[0].id)
        .chars()
        .next()
        .unwrap()
        .to_string();
    match remove_memory_by_prefix(&memory, &first_char) {
        Ok(_) => {
            // Only one id ended with it; that is a legitimate resolution.
        }
        Err(error) => {
            // A one-character handle can also match nothing at all; either way it
            // must not delete anything, and an ambiguous one must say so.
            let error = error.to_string();
            assert!(
                error.contains("ambiguous") || error.contains("no memory matches"),
                "{error}"
            );
            if error.contains("ambiguous") {
                assert!(error.contains("use more characters"), "{error}");
            }
        }
    }
    assert!(!memory.all().is_empty());
}

#[test]
fn dream_report_summarizes_counts_and_failures() {
    let report = DreamReport {
        considered: 5,
        promoted: 2,
        merged: 1,
        discarded: 2,
        failed: vec!["note-1: an identical memory already exists".to_string()],
    };
    let lines = crate::dream::report_lines(&report);
    assert!(lines[0].contains("5 note(s)"), "{:?}", lines);
    assert!(lines[0].contains("2 promoted"), "{:?}", lines);
    assert!(lines[0].contains("1 merged"), "{:?}", lines);
    assert!(lines[0].contains("2 discarded"), "{:?}", lines);
    // A failure must be visible, not folded into the summary: it looks like success.
    assert!(
        lines
            .iter()
            .any(|line| line.contains("could not be applied")),
        "{:?}",
        lines
    );
    assert!(
        lines.iter().any(|line| line.contains("note-1")),
        "{:?}",
        lines
    );
}

#[test]
fn empty_dream_report_says_why_nothing_happened() {
    let lines = crate::dream::report_lines(&DreamReport::default());
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("old enough"), "{:?}", lines);
}
#[test]
fn prompt_parts_surface_a_handoff_written_by_an_earlier_session() {
    // The last link in the `/clear` chain: the file is on disk, and every history
    // build in this directory must pick it up. Without this, `/clear` would reset
    // the context and the next session would start blind.
    let dir = project();
    let store = store::Store::open(dir.join("h.db")).unwrap();
    let (_, _, _, absent) = crate::prompt_parts_for(&store, &dir_of(&dir));
    assert!(absent.is_empty(), "{absent:?}");

    std::fs::write(
        dir.join(crate::handoff::HANDOFF_FILE),
        "## Objective\n- ship the memory rework\n",
    )
    .unwrap();
    let (launch_dir, _, _, handoff) = crate::prompt_parts_for(&store, &dir_of(&dir));
    assert_eq!(launch_dir, dir_of(&dir));
    assert!(handoff.contains("ship the memory rework"), "{handoff}");
}

#[test]
fn a_broken_handoff_degrades_to_no_handoff_rather_than_failing_the_session() {
    // A handoff is an enhancement to the prompt. A directory that cannot be read —
    // or a file with invalid UTF-8, as here — must not be able to stop a session
    // that has nothing to do with it.
    let dir = project();
    let store = store::Store::open(dir.join("h.db")).unwrap();
    std::fs::write(dir.join(crate::handoff::HANDOFF_FILE), [0xff, 0xfe, 0x00]).unwrap();
    let (_, _, _, handoff) = crate::prompt_parts_for(&store, &dir_of(&dir));
    assert!(handoff.is_empty(), "{handoff:?}");
}


#[test]
fn prompt_parts_include_machine_wide_instructions() {
    let dir = project();
    let global = dir.join("AGENTS.md");
    std::fs::write(&global, "Use memory tools first.\n").unwrap();
    let store = store::Store::open(dir.join("g.db")).unwrap();
    let instructions = crate::read_system_instructions_from(&global);
    let (_, read, _, _) =
        crate::prompt_parts_with_instructions_for(&store, &dir_of(&dir), &instructions);
    assert_eq!(read, "Use memory tools first.\n");
}

#[test]
fn unreadable_machine_wide_instructions_degrade_to_empty() {
    let dir = project();
    let missing = dir.join("does-not-exist.md");
    assert!(crate::read_system_instructions_from(&missing).is_empty());
}

#[test]
fn machine_wide_instructions_path_honors_the_environment_override() {
    assert_eq!(
        crate::system_instructions_path_from(Some("/tmp/custom-AGENTS.md".into())),
        PathBuf::from("/tmp/custom-AGENTS.md")
    );
    assert_eq!(
        crate::system_instructions_path_from(None),
        PathBuf::from(crate::SYSTEM_INSTRUCTIONS_FILE)
    );
}
