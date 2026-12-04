/// Hard cap on how much curated memory is injected. The injection competes with
/// the transcript for the same window, and a long prompt measurably degrades
/// instruction-following, so budget is enforced here rather than hoped for.
pub const MEMORY_INJECT_MAX_CHARS: usize = 2_000;

/// Directory name under the project root (or `$HOME`) that holds the files.
pub const MEMORY_DIR: &str = ".agents/memory";

/// The file format version, so a later change can migrate instead of guessing.
pub(super) const FORMAT_VERSION: u64 = 1;

/// JSON keys this module owns. A key outside this list is preserved on rewrite
/// (the user may have added `"ticket": "ABC-1"`), which is why edits go through
/// [`MemoryFile`] rather than being re-serialized from a struct. Keep in sync with
/// the keys [`MemoryFile::from_memory`] writes.
pub const MEMORY_KEYS: &[&str] = &[
    "version",
    "id",
    "kind",
    "scope",
    "project",
    "subject",
    "source_note",
    "session_id",
    "created_at",
    "updated_at",
];

/// One curated memory.
#[derive(Debug, Clone, PartialEq)]
pub struct Memory {
    pub id: String,
    pub scope: String,
    pub project: String,
    pub kind: String,
    pub body: String,
    pub subject: String,
    pub source_note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// Absolute path of the file this was read from. Empty for an entry built in
    /// memory (a test), which keeps the struct constructible without touching disk.
    pub path: String,
}

/// A memory plus its search rank.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryHit {
    pub memory: Memory,
    pub score: f64,
}

