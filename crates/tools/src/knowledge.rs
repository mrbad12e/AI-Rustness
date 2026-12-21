use std::cell::RefCell;

use super::*;

thread_local! {
    /// The delegation run (root session id) this thread's `note_*` tools tag and
    /// search. Set by `chat::run_turn` around each `spawn_blocking` tool call.
    ///
    /// A thread-local rather than a process-wide handle: `execute_tool` runs on a
    /// blocking-pool thread, and one turn is the unit that owns the scope. `None`
    /// means "no run context", so a call made outside a turn behaves as before.
    static NOTE_SCOPE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The scope of the `note_*` calls on this thread, and the guard that puts back
/// whatever was there before.
struct NoteScopeGuard(Option<String>);

impl NoteScopeGuard {
    /// Installs `run` for the duration of `body`, restoring the previous scope on
    /// the way out — including on a panic, since the restore is a `Drop`.
    fn around<R>(run: Option<&str>, body: impl FnOnce() -> R) -> R {
        let previous = NOTE_SCOPE.with(|cell| {
            let mut cell = cell.borrow_mut();
            std::mem::replace(&mut *cell, run.map(str::to_string))
        });
        let _restore = NoteScopeGuard(previous);
        body()
    }

    fn current() -> Option<String> {
        NOTE_SCOPE.with(|cell| cell.borrow().clone())
    }
}

impl Drop for NoteScopeGuard {
    fn drop(&mut self) {
        NOTE_SCOPE.with(|cell| *cell.borrow_mut() = self.0.take());
    }
}

/// Run `body` with notes attributed to `run`, the root session id shared by the
/// leader and every sub-agent it delegated to. That is what makes notes a *shared
/// bus* inside one delegation tree; `None` leaves a note untagged.
pub fn with_note_scope<R>(run: Option<&str>, body: impl FnOnce() -> R) -> R {
    NoteScopeGuard::around(run, body)
}

/// Database path for the knowledge tools (`recall`, `note_*`, `memory_*`).
///
/// A process-wide handle keeps `execute_tool`'s signature stable; tests point it
/// at a temporary database.
pub(super) static KNOWLEDGE_DB: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Point the knowledge tools at a database. Only the first call has an effect,
/// so a test cannot be redirected mid-run by another test in the same process.
pub fn set_knowledge_db(path: impl Into<std::path::PathBuf>) -> bool {
    KNOWLEDGE_DB.set(path.into()).is_ok()
}

/// Open the configured knowledge database. Each call opens its own connection:
/// tools run inside `spawn_blocking` and `Store` is not `Sync`.
pub(super) fn knowledge_store() -> Result<store::Store, String> {
    let path = KNOWLEDGE_DB
        .get()
        .ok_or("this tool needs the harness database, but none is configured in this build")?;
    store::Store::open(path).map_err(|error| format!("opening {}: {}", path.display(), error))
}

pub(super) fn recall(query: &str, limit: usize) -> Result<String, String> {
    let store = knowledge_store()?;
    let hits = store.recall(query, limit).map_err(|e| e.to_string())?;
    if hits.is_empty() {
        // "No match" and "nothing indexed" are different answers: the second means
        // the search cannot be trusted yet.
        let indexed = store.message_index_count().unwrap_or(0);
        if indexed == 0 {
            return Ok(format!(
                "No messages are indexed yet (the transcript index is empty), so nothing can match '{query}'."
            ));
        }
        return Ok(format!(
            "No stored message matches '{query}' ({indexed} messages indexed)."
        ));
    }
    let mut out = format!("{} match(es) for '{query}':\n", hits.len());
    for hit in &hits {
        out.push_str(&format!(
            "\n--- session {} ({}) | {} | seq {} | {}\n{}\n",
            short_session(&hit.session_id),
            if hit.title.is_empty() {
                "untitled"
            } else {
                &hit.title
            },
            hit.role,
            hit.seq,
            hit.created_at,
            hit.excerpt
        ));
    }
    Ok(out)
}

pub(super) fn short_session(id: &str) -> String {
    let digits: String = id
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(8)
        .collect();
    if digits.is_empty() {
        id.to_string()
    } else {
        digits
    }
}

pub(super) fn note_add(kind: &str, body: &str, subject: &str) -> Result<String, String> {
    let store = knowledge_store()?;
    let run = NoteScopeGuard::current();
    let note = store
        .add_note(run.as_deref(), kind, body, subject)
        .map_err(|e| e.to_string())?;
    let shared = if run.is_some() {
        " It is tagged with this delegation run, so the leader and the other sub-agents can find it with note_search scope \"run\"."
    } else {
        ""
    };
    Ok(format!(
        "Recorded note {} [{}]. Notes are not injected later; search them with note_search.{shared}",
        short_session(&note.id),
        note.kind
    ))
}

/// Which notes `note_search` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoteSearchScope {
    /// Every live note, from every session (the historical behaviour).
    All,
    /// The current delegation run plus untagged notes.
    Run,
}

pub(super) fn note_search(
    query: &str,
    limit: usize,
    scope: NoteSearchScope,
) -> Result<String, String> {
    let store = knowledge_store()?;
    let run = match scope {
        NoteSearchScope::All => None,
        NoteSearchScope::Run => NoteScopeGuard::current(),
    };
    let hits = store
        .search_notes_scoped(query, limit, run.as_deref())
        .map_err(|e| e.to_string())?;
    if hits.is_empty() {
        let total = store.count_notes().unwrap_or(0);
        let which = if run.is_some() { " in this run" } else { "" };
        return Ok(format!(
            "No note matches '{query}'{which} ({total} notes stored)."
        ));
    }
    let mut out = format!("{} note(s) match '{query}':\n", hits.len());
    for hit in &hits {
        out.push_str(&format!(
            "\n- {} [{}]{}: {}\n",
            short_session(&hit.note.id),
            hit.note.kind,
            if hit.note.subject.is_empty() {
                String::new()
            } else {
                format!(" ({})", hit.note.subject)
            },
            hit.note.body
        ));
    }
    Ok(out)
}
