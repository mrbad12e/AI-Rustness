//! In-memory `TodoStore` implementation.

use std::collections::BTreeMap;
use std::sync::RwLock;

use anyhow::{Result, bail};

use super::todos::{NewTodo, Todo, TodoFilter, TodoId, TodoStats, TodoStore};

/// A `TodoStore` backed by an in-memory `BTreeMap`, ordered newest-first.
///
/// Good enough for testing and single-session use. Persistence across restarts
/// is intentionally out of scope for this crate; a SQLite-backed store can be
/// added later by implementing `TodoStore` against `crates/store`.
pub struct MemoryTodoStore {
    inner: RwLock<BTreeMap<TodoId, Todo>>,
}

impl Default for MemoryTodoStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryTodoStore {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(BTreeMap::new()),
        }
    }
}

impl TodoStore for MemoryTodoStore {
    fn add(&self, new: NewTodo) -> Result<Todo> {
        if new.title.trim().is_empty() {
            bail!("refusing to create a TODO with an empty title");
        }
        let todo = Todo::owned(new.title, new.owner, new.owner_label);
        let id = todo.id;
        self.inner.write().unwrap().insert(id, todo.clone());
        Ok(todo)
    }

    fn toggle(&self, id: TodoId, completed: bool) -> Result<Todo> {
        let mut map = self.inner.write().unwrap();
        let todo = map
            .get_mut(&id)
            .ok_or_else(|| anyhow::anyhow!("TODO {} not found", id.short()))?;
        todo.completed = completed;
        Ok(todo.clone())
    }

    fn rename(&self, id: TodoId, title: String) -> Result<Todo> {
        if title.trim().is_empty() {
            bail!("refusing to rename a TODO to an empty title");
        }
        let mut map = self.inner.write().unwrap();
        let todo = map
            .get_mut(&id)
            .ok_or_else(|| anyhow::anyhow!("TODO {} not found", id.short()))?;
        todo.title = title;
        Ok(todo.clone())
    }

    fn remove(&self, id: TodoId) -> Result<()> {
        let mut map = self.inner.write().unwrap();
        if map.remove(&id).is_none() {
            bail!("TODO {} not found", id.short());
        }
        Ok(())
    }

    fn get(&self, id: TodoId) -> Result<Todo> {
        let map = self.inner.read().unwrap();
        map.get(&id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("TODO {} not found", id.short()))
    }

    fn list(&self, filter: TodoFilter) -> Vec<Todo> {
        let map = self.inner.read().unwrap();
        let mut todos: Vec<_> = map
            .values()
            .filter(|todo| match filter {
                TodoFilter::All => true,
                TodoFilter::Active => !todo.completed,
                TodoFilter::Completed => todo.completed,
            })
            .cloned()
            .collect();
        // Newest first: BTreeMap is ordered by TodoId (UUIDv7, time-ordered), so
        // reverse iteration gives newest first.
        todos.reverse();
        todos
    }

    fn stats(&self) -> TodoStats {
        let map = self.inner.read().unwrap();
        let mut stats = TodoStats::default();
        for todo in map.values() {
            stats.total += 1;
            if todo.completed {
                stats.completed += 1;
            } else {
                stats.active += 1;
            }
        }
        stats
    }

    fn clear(&self) {
        self.inner.write().unwrap().clear();
    }
}

impl MemoryTodoStore {
    pub(crate) fn replace_all(&self, todos: Vec<Todo>) {
        let mut map = self.inner.write().unwrap();
        map.clear();
        map.extend(todos.into_iter().map(|todo| (todo.id, todo)));
    }

    pub(crate) fn all(&self) -> Vec<Todo> {
        self.list(TodoFilter::All)
    }
}
