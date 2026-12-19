//! Tests for the dreaming (curation) pass.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{
    Candidate, Memory, MemoryStore, Note, Store, Verdict, apply, build_prompt, parse_json_verdicts,
    parse_verdicts, select_candidates,
};

/// A project directory that deletes itself when the test ends.
///
/// These tests used to leave one `harness-*` directory behind per test, so a
/// handful of `cargo test` runs filled `/tmp` with empty folders that nothing ever
/// pruned. Cleaning up here costs nothing and needs no dependency.
struct Scratch(PathBuf);

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // A failed cleanup must not turn a passing assertion into a panic while
        // unwinding from a failing one.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Memory is files, so each test gets its own project directory.
fn project() -> Scratch {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "harness-dream-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

fn memory_for(dir: &std::path::Path) -> MemoryStore {
    // A home *inside* the project dir, so each test's global entries are private to
    // it; sharing one would let a promoted global leak into an unrelated test.
    MemoryStore::with_home(dir.to_string_lossy().to_string(), dir.join("home"))
}

fn note(id: &str, subject: &str, body: &str) -> Note {
    Note {
        id: id.to_string(),
        session_id: None,
        kind: "fact".to_string(),
        body: body.to_string(),
        subject: subject.to_string(),
        created_at: "2026-01-01T00:00:00.000Z".to_string(),
        hits: 0,
        superseded_by: None,
    }
}

fn candidate(id: &str, subject: &str, body: &str, related: Vec<Memory>) -> Candidate {
    Candidate {
        note: note(id, subject, body),
        related,
    }
}

fn candidates() -> Vec<Candidate> {
    vec![
        candidate("n1", "", "cargo test takes 40s", vec![]),
        candidate("n2", "crates/tools", "bash runs under bwrap", vec![]),
        candidate("n3", "", "was debugging the parser", vec![]),
    ]
}

mod apply;
mod failures;
mod json;
mod parsing;
mod prompt;
mod selection;
