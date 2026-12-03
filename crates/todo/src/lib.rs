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

mod memory;
mod todos;

pub use memory::MemoryTodoStore;
pub use todos::{NewTodo, Todo, TodoFilter, TodoId, TodoStats, TodoStore};

#[cfg(test)]
#[path = "../test/todos.rs"]
mod tests;
