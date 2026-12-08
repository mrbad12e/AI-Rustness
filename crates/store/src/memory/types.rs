/// Hard cap on how much curated memory is injected. The injection competes with
/// the transcript for the same window, and a long prompt measurably degrades
/// instruction-following, so budget is enforced here rather than hoped for.
pub const MEMORY_INJECT_MAX_CHARS: usize = 2_000;

/// Directory name under the project root (or `$HOME`) that holds the files.
pub const MEMORY_DIR: &str = ".agents/memory";

/// The file format version, so a later change can migrate instead of guessing.
pub(super) const FORMAT_VERSION: u64 = 1;

/// The directory retired entries are moved to, under a memory directory.
///
/// Retiring must not delete: `.agents/` is git-ignored in this project, so a
/// memory file has no history to fall back on and a bad `/memorize` pass would
/// otherwise be unrecoverable. [`super::memory_files`] only reads the top level,
/// so this subdirectory is invisible to the prompt — the entry stops being
/// injected without the text being lost.
pub const MEMORY_TRASH_DIR: &str = ".trash";

/// How much of a body is shown when an entry has no `summary:` header.
///
/// The prompt shows one line per entry, so an entry without an explicit summary
/// still needs a bounded form. This is a *display* rule, not a storage limit: the
/// full body stays in the file and is reachable with `memory_search`, `read_file`,
/// or `read_lines`.
pub const MEMORY_SUMMARY_CHARS: usize = 120;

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
    /// One-line form injected into the prompt, or empty when the entry has none
    /// (then the first sentence of `body` is used).
    ///
    /// This is what makes a detailed memory affordable: the *prompt* carries an
    /// index of short summaries, while the body — symptom, cause, fix, how to
    /// verify — stays in the file and is reached with `memory_search` or
    /// `read_file`. Without the split, richer entries can only crowd each other
    /// out of a fixed budget.
    pub summary: String,
    /// Ids of entries this one absorbed during a merge, so `git` and the file
    /// itself record where a fact came from after the source files are retired.
    pub merged_from: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    /// Absolute path of the file this was read from. Empty for an entry built in
    /// memory (a test), which keeps the struct constructible without touching disk.
    pub path: String,
}

impl Memory {
    /// The line injected into the prompt for this entry: the `summary:` header
    /// when there is one, otherwise the first sentence of the body, bounded by
    /// [`MEMORY_SUMMARY_CHARS`].
    ///
    /// Falling back to the body is what keeps every file written before the
    /// `summary:` key existed working unchanged.
    pub fn injected_line(&self) -> String {
        let summary = if self.summary.trim().is_empty() {
            first_sentence(&self.body)
        } else {
            self.summary.trim().to_string()
        };
        clip_chars(&summary, MEMORY_SUMMARY_CHARS)
    }
}

/// The first sentence of `text`, flattened onto one line.
///
/// A body is often "Symptom … Cause … Fix …"; the first sentence is the closest
/// thing to the durable fact, and it is what an entry written before `summary:`
/// existed can offer without any migration.
fn first_sentence(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.find(". ") {
        Some(end) => flat[..=end].trim().to_string(),
        None => flat,
    }
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

/// A memory plus its search rank.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryHit {
    pub memory: Memory,
    pub score: f64,
}

