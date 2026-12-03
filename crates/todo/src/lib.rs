//! A small TODO list feature for the harness.
//!
//! The `todo` crate is dependency-light: it owns the `Todo` data model and a
//! `TodoStore` trait, plus a default in-memory implementation. It knows nothing
//! about HTTP, async runtimes, SQLite, or the UI, so the binary, the TUI, and
//! commands can all share the same types without pulling in heavy dependencies.
//!
//! Layout:
//! - `todos`: `Todo`, `TodoId`, `NewTodo`, and the `TodoStore` trait.
//! - `memory`: an in-memory `TodoStore` backed by a `Vec`.

mod api;
mod memory;
mod todos;

pub use api::TodoApi;
pub use memory::MemoryTodoStore;
pub use todos::{NewTodo, Todo, TodoFilter, TodoId, TodoStats, TodoStore};

/// Process-wide TODO list shared by the model's `todo_*` tools and the TUI.
///
/// Both the executor and the UI resolve the same instance, so a list rendered
/// by the UI is always the list the tools mutate instead of a copy that drifts.
pub fn todo_api() -> &'static TodoApi {
	static API: std::sync::OnceLock<TodoApi> = std::sync::OnceLock::new();
	API.get_or_init(TodoApi::new)
}

#[cfg(test)]
#[path = "../test/todos.rs"]
mod tests;
