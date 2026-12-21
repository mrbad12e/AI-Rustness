use super::*;

/// Roots for the memory tools: the project directory (`<root>/.agents/memory/`)
/// and the directory that owns global memory (`<home>/.agents/memory/`).
///
/// Set once at startup by the binary, like `KNOWLEDGE_DB`, so `execute_tool`
/// keeps its signature. Tests point it at a temp directory instead: memory is
/// real files, and a tool test must never write into the developer's repo or
/// `$HOME`.
pub(super) struct MemoryRoots(std::path::PathBuf, std::path::PathBuf);

impl MemoryRoots {
    fn project(&self) -> String {
        self.0.to_string_lossy().to_string()
    }

    fn store(&self) -> store::MemoryStore {
        let memory = store::MemoryStore::with_home(self.project(), self.1.clone());
        match SYSTEM_MEMORY_ROOT.get() {
            Some(dir) => memory.with_system_root(dir.clone()),
            None => memory,
        }
    }
}

pub(super) static MEMORY_ROOTS: OnceLock<MemoryRoots> = OnceLock::new();

/// The machine-wide memory directory the tools read, when the binary installed one.
///
/// Separate from [`MEMORY_ROOTS`] so a tools test that only sets project and home
/// cannot read the host's `/etc`. The binary sets it at startup; without it the
/// tools simply do not see system entries.
pub(super) static SYSTEM_MEMORY_ROOT: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Point the memory tools at a machine-wide directory. Only the first call has an
/// effect, like [`set_memory_roots`].
pub fn set_system_memory_root(dir: impl Into<std::path::PathBuf>) -> bool {
    SYSTEM_MEMORY_ROOT.set(dir.into()).is_ok()
}

/// Point the memory tools at `project` and `home`. Only the first call has an
/// effect, so one test cannot redirect another mid-run.
pub fn set_memory_roots(
    project: impl Into<std::path::PathBuf>,
    home: impl Into<std::path::PathBuf>,
) -> bool {
    MEMORY_ROOTS
        .set(MemoryRoots(project.into(), home.into()))
        .is_ok()
}

/// The project directory memory entries are written under, falling back to the
/// process CWD when no roots were configured.
pub(super) fn memory_project() -> String {
    match MEMORY_ROOTS.get() {
        Some(roots) => roots.project(),
        None => std::env::current_dir()
            .map(|dir| dir.to_string_lossy().to_string())
            .unwrap_or_default(),
    }
}

pub(super) fn memory_store() -> store::MemoryStore {
    match MEMORY_ROOTS.get() {
        Some(roots) => roots.store(),
        None => store::MemoryStore::new(memory_project()),
    }
}

pub(super) fn memory_add(
    scope: &str,
    kind: &str,
    body: &str,
    subject: &str,
) -> Result<String, String> {
    // Memory is files, not rows, so this needs no database: a `project` entry
    // lands next to the code it describes and a `global` one in `~/.agents`.
    let memory = memory_store()
        .add(scope, kind, body, subject, None)
        .map_err(|e| format!("{:#}", e))?;
    Ok(format!(
        "Added {} memory {} at {}. It will be injected into the system prompt of later sessions{}.",
        memory.scope,
        store::short_id(&memory.id),
        memory.path,
        if memory.scope == "project" {
            format!(" in {}", memory.project)
        } else {
            String::new()
        }
    ))
}

pub(super) fn memory_search(query: &str, limit: usize) -> Result<String, String> {
    let memories = memory_store();
    let hits = memories.search(query, limit);
    if hits.is_empty() {
        let total = memories.count();
        return Ok(format!(
            "No memory matches '{query}' ({total} entries; the applicable ones are already in the system prompt)."
        ));
    }
    let mut out = format!("{} memory match(es) for '{query}':\n", hits.len());
    for hit in &hits {
        // `store::short_id` slices the tail of a UUIDv7, which is the handle the
        // user can paste into `/memory`; the leading digits are a timestamp shared
        // by every entry created in the same ~49-day window.
        out.push_str(&format!(
            "\n- {} [{}] {}: {}\n",
            store::short_id(&hit.memory.id),
            hit.memory.scope,
            hit.memory.kind,
            hit.memory.body
        ));
    }
    Ok(out)
}
