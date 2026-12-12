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


mod handoff_checks;
mod facts;
mod clear;
mod injection;
mod curation;
mod orient;
mod plan;
mod report;
mod schema;
