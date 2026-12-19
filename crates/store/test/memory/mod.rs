//! Tests for curated memory: the file format, the scoped store, and the block.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{
    MEMORY_INJECT_MAX_CHARS, Memory, MemoryFile, MemoryStore, Store, render_memory_block, short_id,
};

/// A project directory that deletes itself when the test ends, so a test run does
/// not leave one `harness-mem-*` directory per test in `/tmp` forever.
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
        // Cleanup must never panic: it runs while a failing test unwinds.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A temp directory acting as a project root. Memory is files, so the tests need
/// real paths; each call gets its own so they cannot see each other's entries.
fn project() -> Scratch {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "harness-mem-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

/// A store whose global scope also lives in a temp directory. Without this the
/// `global` tests would write into the real `~/.agents/memory/`, where they collide
/// with the next run and with the developer's own entries. The home sits *inside*
/// the project dir so each test's global entries stay private to it.
fn store_for(dir: &std::path::Path) -> MemoryStore {
    MemoryStore::with_home(dir.to_string_lossy().to_string(), dir.join("home"))
}

/// [`store_for`], spelled the way the other memory tests spell it.
fn memory_for(dir: &std::path::Path) -> MemoryStore {
    store_for(dir)
}

mod legacy;
mod parsing;
mod reading;
mod rendering;
mod scopes;
mod scoping;
mod search;
mod shim;
mod system;
mod updates;
mod writing;
