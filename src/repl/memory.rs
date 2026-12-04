use super::*;

/// Replaces older turns with a model-written summary so the next request fits
/// the context window. The store keeps the raw rows; only the compaction point
/// and summary are persisted, and the summary is replayed on resume.
#[allow(clippy::too_many_arguments)]
/// Outcome of one `/dream` curation pass, for either front end to report.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DreamReport {
    pub considered: usize,
    pub promoted: usize,
    pub merged: usize,
    pub discarded: usize,
    /// Verdicts that could not be applied, with the reason.
    pub failed: Vec<String>,
}

/// Render the curated-memory list plus its budget usage.
///
/// The budget is shown because it is the real constraint: memory competes with the
/// transcript for the same window, so "38 entries, 1.9k/2.0k chars" is the
/// information a user needs to decide what to prune. Each row also names its file,
/// because the files are the source of truth and the point of moving memory out of
/// the database is that the user can open one.
pub fn memory_report(memory: &store::MemoryStore) -> Result<Vec<String>> {
    let project = memory.project().to_string();
    let (memories, unreadable) = memory.all_reported();
    if memories.is_empty() && unreadable.is_empty() {
        return Ok(vec![format!(
            "No curated memory. The model can add some with memory_add, or `/dream` can promote old notes. \
             Entries are files under {} or $HOME/.agents/memory/.",
            store::memory_dir("project", &project)
                .map(|dir| dir.display().to_string())
                .unwrap_or_else(|_| ".agents/memory/".to_string()),
        )]);
    }
    let block = store::render_memory_block(&memories);
    let chars = block.chars().count();
    let mut lines = vec![format!(
        "{} memor{} for this directory ({}/{} chars of the prompt budget):",
        memories.len(),
        if memories.len() == 1 { "y" } else { "ies" },
        chars,
        store::MEMORY_INJECT_MAX_CHARS
    )];
    for memory in &memories {
        lines.push(format!(
            "  {} [{}]{} {}",
            short_id(&memory.id),
            memory.scope,
            if memory.subject.is_empty() {
                String::new()
            } else {
                format!(" ({})", memory.subject)
            },
            memory.body
        ));
        lines.push(format!("      {}", memory.path));
    }
    // A file that cannot be parsed would otherwise just be missing, and the user
    // would edit the others wondering why this one has no effect.
    for problem in &unreadable {
        lines.push(format!("  ! could not read {}", problem));
    }
    Ok(lines)
}

/// Remove a memory by unique id prefix, so a user can act on the short handle
/// `/memory` prints without copying the whole UUID. An ambiguous prefix is an
/// error that names the candidates, matching the TODO tools' behaviour.
///
/// `MemoryStore::find` accepts both ends of the id, since the printed handle is the
/// tail (see [`store::short_id`]) and a hand-written file may carry any id.
pub fn remove_memory_by_prefix(memory: &store::MemoryStore, prefix: &str) -> Result<String> {
    let removed = memory.remove(prefix.trim())?;
    Ok(removed.id)
}

/// Edit a memory's body in place, by unique id prefix.
///
/// Editing is the operation files make possible: the id, the file path, and every
/// field this version does not know about are preserved, so a correction keeps its
/// place in `git` history instead of arriving as a new entry plus an old one.
pub fn edit_memory_by_prefix(
    memory: &store::MemoryStore,
    prefix: &str,
    body: &str,
) -> Result<String> {
    let entry = memory.update(prefix.trim(), body, None)?;
    Ok(entry.id)
}

/// The handle a memory is shown by; see [`store::short_id`] for why it is taken
/// from the end of the id. Kept as a wrapper so both front ends and the tests
/// share one spelling.
pub fn short_id(id: &str) -> String {
    store::short_id(id)
}

