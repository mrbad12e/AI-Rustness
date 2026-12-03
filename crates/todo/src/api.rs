//! Handle to the process-wide TODO list.
//!
//! The model's `todo_*` tools (`crates/tools`) and the TUI panel both go
//! through this type. It wraps a `MemoryTodoStore` and records every mutation's
//! resulting list as a JSON snapshot, so a caller that cannot depend on this
//! crate (the TUI renders plain rows) can still show exactly what the tools
//! produced rather than re-deriving it from the model's prose.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use serde::Serialize;

use crate::memory::MemoryTodoStore;
use crate::todos::{NewTodo, Todo, TodoFilter, TodoId, TodoStats, TodoStore};

/// One item as the UI shows it: a short handle, a title, and completion state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TodoItem {
    /// The 16-char handle `todo_list` prints, so a user can act on it.
    pub id: String,
    pub title: String,
    pub completed: bool,
}

impl TodoItem {
    fn from_todo(todo: &Todo) -> Self {
        Self {
            id: todo.id.short(),
            title: todo.title.clone(),
            completed: todo.completed,
        }
    }
}

/// A whole list plus its counts, which is all the UI needs to draw a panel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TodoSnapshot {
    /// Newest first, matching `todo_list`.
    pub items: Vec<TodoItem>,
    pub total: usize,
    pub active: usize,
    pub completed: usize,
}

impl TodoSnapshot {
    /// Render as JSON for `tui::Update::Todos`, which carries an opaque string
    /// so the UI crate stays free of `todo` and `serde` model types.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }

    /// The snapshot's current list, for tests and callers that want the data.
    pub fn store_snapshot(store: &dyn TodoStore) -> Self {
        let todos = store.list(TodoFilter::All);
        let stats = store.stats();
        Self {
            items: todos.iter().map(TodoItem::from_todo).collect(),
            total: stats.total,
            active: stats.active,
            completed: stats.completed,
        }
    }
}

/// Shared handle over an in-memory TODO store.
///
/// Cloneable so a caller can keep one for the duration of a turn without
/// borrowing the process-wide `OnceLock`. The `Arc` keeps every clone pointing
/// at the same list.
#[derive(Clone, Default)]
pub struct TodoApi {
    store: Arc<MemoryTodoStore>,
    /// Invoked with a fresh snapshot after every successful mutation, so a
    /// front end can show the list without polling or guessing what changed.
    listener: Arc<Mutex<Option<Arc<dyn Fn(TodoSnapshot) + Send + Sync>>>>,
}

impl TodoApi {
    pub fn new() -> Self {
        Self {
            store: Arc::new(MemoryTodoStore::new()),
            listener: Arc::new(Mutex::new(None)),
        }
    }

    /// Register a callback that runs after each successful mutation.
    ///
    /// The callback receives the complete new list rather than a delta: a
    /// panel that repaints from a full snapshot cannot drift out of sync, and a
    /// dropped or coalesced notification is harmless on the next repaint.
    pub fn set_listener(&self, listener: Option<Arc<dyn Fn(TodoSnapshot) + Send + Sync>>) {
        *self.listener.lock().unwrap() = listener;
    }

    fn emit(&self) {
        // Clone the callback out before calling it so a listener that reads the
        // list back cannot deadlock on this lock.
        let listener = self.listener.lock().unwrap().clone();
        if let Some(listener) = listener {
            listener(self.snapshot());
        }
    }

    fn snapshot(&self) -> TodoSnapshot {
        TodoSnapshot::store_snapshot(self.store.as_ref())
    }

    pub fn add(&self, title: String) -> Result<Todo> {
        let todo = self.store.add(NewTodo::new(title))?;
        self.emit();
        Ok(todo)
    }

    pub fn toggle(&self, id: TodoId, completed: bool) -> Result<Todo> {
        let todo = self.store.toggle(id, completed)?;
        self.emit();
        Ok(todo)
    }

    pub fn rename(&self, id: TodoId, title: String) -> Result<Todo> {
        let todo = self.store.rename(id, title)?;
        self.emit();
        Ok(todo)
    }

    pub fn remove(&self, id: TodoId) -> Result<()> {
        self.store.remove(id)?;
        self.emit();
        Ok(())
    }

    pub fn get(&self, id: TodoId) -> Result<Todo> {
        self.store.get(id)
    }

    pub fn list(&self, filter: TodoFilter) -> Vec<Todo> {
        self.store.list(filter)
    }

    pub fn stats(&self) -> TodoStats {
        self.store.stats()
    }

    /// The current list, ready to hand to the UI.
    pub fn snapshot_json(&self) -> String {
        self.snapshot().to_json()
    }

    /// Resolve a full UUID or a prefix of it, or of the short handle, to a
    /// single id. Errors explain what to try next.
    pub fn resolve(&self, raw: &str) -> Result<TodoId> {
        let raw = raw.trim();
        if raw.is_empty() {
            // `starts_with("")` matches everything, so an empty id would either
            // look ambiguous or, with one TODO stored, silently target it.
            return Err(anyhow::anyhow!(
                "empty TODO id; run todo_list to see the current ids"
            ));
        }
        if let Ok(id) = TodoId::parse(raw) {
            return Ok(id);
        }
        let matches: Vec<Todo> = self
            .store
            .list(TodoFilter::All)
            .into_iter()
            .filter(|todo| {
                // A prefix of either the displayed handle or the full UUID.
                // Matching the handle exactly was not enough: the ambiguity
                // error says "use more characters", so a prefix has to work.
                todo.id.short().starts_with(raw) || todo.id.to_string().starts_with(raw)
            })
            .collect();
        match matches.len() {
            1 => Ok(matches[0].id),
            0 => Err(anyhow::anyhow!(
                "no TODO matches id '{raw}'; run todo_list to see the current ids"
            )),
            _ => {
                let candidates: Vec<String> = matches
                    .iter()
                    .map(|todo| format!("{} ({})", todo.id.short(), todo.title))
                    .collect();
                Err(anyhow::anyhow!(
                    "id '{}' is ambiguous ({} TODOs match): {}; use more characters or the full id",
                    raw,
                    matches.len(),
                    candidates.join(", ")
                ))
            }
        }
    }
}

#[cfg(test)]
mod todo_api_tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn snapshot_orders_newest_first_and_counts() {
        let api = TodoApi::new();
        let a = api.add("first".to_string()).unwrap();
        let b = api.add("second".to_string()).unwrap();
        api.toggle(b.id, true).unwrap();

        let snapshot = api.snapshot();
        assert_eq!(snapshot.items.len(), 2);
        assert_eq!(snapshot.items[0].title, "second");
        assert!(snapshot.items[0].completed);
        assert_eq!(snapshot.items[1].title, "first");
        assert_eq!((snapshot.total, snapshot.active, snapshot.completed), (2, 1, 1));

        // Ids in the snapshot are the short handles the tools print.
        assert_eq!(snapshot.items[0].id, b.id.short());
        assert_eq!(snapshot.items[1].id, a.id.short());
    }

    #[test]
    fn snapshot_json_is_parseable_and_stable() {
        let api = TodoApi::new();
        api.add("only".to_string()).unwrap();
        let raw = api.snapshot_json();
        let parsed: Value = serde_json::from_str(&raw).expect("snapshot json");
        assert_eq!(parsed["total"], 1);
        assert_eq!(parsed["items"][0]["title"], "only");
        assert_eq!(parsed["items"][0]["completed"], false);
        assert!(parsed["items"][0]["id"].as_str().unwrap().len() == 16);
    }

    #[test]
    fn empty_snapshot_serializes_to_zeros() {
        let raw = TodoApi::new().snapshot_json();
        let parsed: Value = serde_json::from_str(&raw).expect("snapshot json");
        assert_eq!(parsed["items"].as_array().unwrap().len(), 0);
        assert_eq!(parsed["total"], 0);
    }

    #[test]
    fn resolve_accepts_prefixes_of_short_and_full_ids() {
        let api = TodoApi::new();
        let todo = api.add("resolve me".to_string()).unwrap();

        assert_eq!(api.resolve(&todo.id.short()).unwrap(), todo.id);
        assert_eq!(api.resolve(&todo.id.to_string()).unwrap(), todo.id);

        let short = todo.id.short();
        assert_eq!(api.resolve(&short[..8]).unwrap(), todo.id);
    }

    #[test]
    fn resolve_rejects_empty_missing_and_ambiguous_ids() {
        let api = TodoApi::new();
        assert!(api.resolve("").unwrap_err().to_string().contains("empty TODO id"));

        api.add("one".to_string()).unwrap();
        api.add("two".to_string()).unwrap();
        // A short handle is the *trailing* 16 hex digits — random bits — so two ids
        // share a first character only by chance (1/16). Picking one id's first
        // character and assuming the other matches made this test flaky: when they
        // differed the lookup resolved to a single id and `unwrap_err` panicked.
        // 32 handles into 16 possible first characters must collide, and the
        // collision is what makes the prefix ambiguous.
        for index in 0..32 {
            api.add(format!("filler {index}")).unwrap();
        }
        let mut buckets: std::collections::HashMap<char, Vec<String>> =
            std::collections::HashMap::new();
        for todo in api.list(crate::todos::TodoFilter::All) {
            let short = todo.id.short();
            let first = short.chars().next().expect("handles are not empty");
            buckets.entry(first).or_default().push(short);
        }
        let shared = buckets
            .iter()
            .find(|(_, handles)| handles.len() >= 2)
            .map(|(first, _)| *first)
            .expect("32 handles over 16 first characters must collide");
        let error = api
            .resolve(&shared.to_string())
            .unwrap_err()
            .to_string();
        assert!(error.contains("ambiguous"), "{error}");
        assert!(error.contains(&shared.to_string()), "{error}");

        assert!(api.resolve("zzzzzzzz").unwrap_err().to_string().contains("no TODO matches"));
    }

    #[test]
fn short_handles_stay_unique_within_a_burst() {
        let api = TodoApi::new();
        let mut ids = std::collections::HashSet::new();
        for i in 0..200 {
            let todo = api.add(format!("t{i}")).unwrap();
            assert!(ids.insert(todo.id.short()), "duplicate short handle at {i}");
        }
        assert_eq!(api.stats().total, 200);
    }

    #[test]
    fn listener_sees_a_full_snapshot_after_every_mutation() {
        let api = TodoApi::new();
        let seen: Arc<Mutex<Vec<TodoSnapshot>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        api.set_listener(Some(Arc::new(move |snapshot: TodoSnapshot| {
            sink.lock().unwrap().push(snapshot);
        })));

        let todo = api.add("watch me".to_string()).unwrap();
        api.toggle(todo.id, true).unwrap();
        api.rename(todo.id, "renamed".to_string()).unwrap();
        api.remove(todo.id).unwrap();

        let snapshots = seen.lock().unwrap();
        assert_eq!(snapshots.len(), 4, "each mutation notifies once");
        // Every notification carries the whole list, not just the delta.
        assert_eq!(snapshots[0].total, 1);
        assert!(snapshots[1].items[0].completed);
        assert_eq!(snapshots[2].items[0].title, "renamed");
        assert_eq!(snapshots[3].total, 0);
    }

    #[test]
    fn failed_mutations_do_not_notify() {
        let api = TodoApi::new();
        let calls = Arc::new(Mutex::new(0usize));
        let counter = Arc::clone(&calls);
        api.set_listener(Some(Arc::new(move |_: TodoSnapshot| {
            *counter.lock().unwrap() += 1;
        })));

        // An empty title is rejected, so the panel must not be told otherwise.
        assert!(api.add("   ".to_string()).is_err());
        assert_eq!(*calls.lock().unwrap(), 0);

        // A listener may be removed again (e.g. when the TUI closes).
        api.set_listener(None);
        api.add("quiet".to_string()).unwrap();
        assert_eq!(*calls.lock().unwrap(), 0);
    }
}