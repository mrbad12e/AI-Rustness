use super::*;

use std::cell::RefCell;

/// Which session a `todo_*` call belongs to.
///
/// Set by `chat::run_turn` around each blocking tool call, the same way the note
/// scope is. One list is not shared between the leader and its sub-agents: the
/// leader's plan and an explorer's checklist are different work, and mixing them
/// made the TUI pane unreadable and let any session toggle another's items by id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TodoOwner {
    /// Session id. Empty means "no scope", which keeps direct/test calls on the
    /// historical global list.
    id: String,
    /// Display label (`leader`, the agent name). Never used for matching.
    label: String,
}

impl TodoOwner {
    /// The filter a call should use: `None` when there is no scope, so callers
    /// outside a turn (and the tool tests) still see every item.
    fn scope(&self) -> Option<&str> {
        if self.id.is_empty() {
            None
        } else {
            Some(self.id.as_str())
        }
    }

    fn is_labelled(&self) -> bool {
        !self.label.is_empty()
    }
}

thread_local! {
    /// The owner of the `todo_*` calls on this thread. `None` outside a turn.
    static TODO_OWNER: RefCell<Option<TodoOwner>> = const { RefCell::new(None) };
}

/// The installed owner, and the guard that puts the previous one back.
struct TodoOwnerGuard(Option<TodoOwner>);

impl TodoOwnerGuard {
    fn around<R>(owner: Option<&str>, label: Option<&str>, body: impl FnOnce() -> R) -> R {
        let next = owner.map(|id| TodoOwner {
            id: id.to_string(),
            label: label.unwrap_or("").to_string(),
        });
        let previous = TODO_OWNER.with(|cell| {
            let mut cell = cell.borrow_mut();
            std::mem::replace(&mut *cell, next)
        });
        let _restore = TodoOwnerGuard(previous);
        body()
    }

    fn current() -> TodoOwner {
        TODO_OWNER
            .with(|cell| cell.borrow().clone())
            .unwrap_or_default()
    }
}

impl Drop for TodoOwnerGuard {
    fn drop(&mut self) {
        TODO_OWNER.with(|cell| *cell.borrow_mut() = self.0.take());
    }
}

/// Run `body` with `todo_*` tools scoped to `owner` (a session id) and `label`.
///
/// `None` restores the unscoped, process-wide behaviour, so a direct caller and
/// the tests keep working without inventing a session.
pub fn with_todo_owner<R>(owner: Option<&str>, label: Option<&str>, body: impl FnOnce() -> R) -> R {
    TodoOwnerGuard::around(owner, label, body)
}

/// The process-wide TODO list shared by the `todo_*` tools and the TUI panel.
///
/// Both sides resolve the same instance, so a list the user sees in the TUI is
/// the list these tools mutate. Each item carries an owner (the session id of
/// the turn that created it), and the tools below only ever see the caller's own
/// owner; the UI snapshot carries every group so the pane can label them.
pub(super) fn todo_api_handle() -> &'static TodoApi {
    todo_api()
}

pub(super) fn resolve_todo_id(raw: &str) -> Result<todo::TodoId, String> {
    todo_api_handle()
        .resolve_for(TodoOwnerGuard::current().scope(), raw)
        .map_err(|error| error.to_string())
}

pub(super) fn todo_add(title: String) -> Result<String, String> {
    let owner = TodoOwnerGuard::current();
    let todo = todo_api_handle()
        .add_owned(title, owner.id, owner.label)
        .map_err(|error| error.to_string())?;
    Ok(format!("Added TODO {}: {}", todo.id.short(), todo.title))
}

pub(super) fn todo_list(filter: TodoFilter) -> Result<String, String> {
    let api = todo_api_handle();
    let owner = TodoOwnerGuard::current();
    let scope = owner.scope();
    let todos = api.list_for(scope, filter);
    let stats = api.stats_for(scope);
    let mut output = String::new();
    // Naming the owner is what stops a sub-agent's list from reading as the
    // leader's plan (and the reverse).
    if owner.is_labelled() {
        output.push_str(&format!("owner: {}\n", owner.label));
    }
    if todos.is_empty() {
        output.push_str(match filter {
            TodoFilter::All => "No TODOs.\n",
            TodoFilter::Active => "No active TODOs.\n",
            TodoFilter::Completed => "No completed TODOs.\n",
        });
    } else {
        for todo in &todos {
            output.push_str(&format!("{}\n", todo));
        }
    }
    // The totals describe the whole list, so the line names the filter that
    // produced the rows above them: "7 total, 1 active" beside one row reads as a
    // contradiction otherwise.
    let shown = match filter {
        TodoFilter::All => "all".to_string(),
        TodoFilter::Active => "active".to_string(),
        TodoFilter::Completed => "completed".to_string(),
    };
    output.push_str(&format!(
        "showing {} ({}/{}); list totals: {} total, {} active, {} completed",
        shown,
        todos.len(),
        stats.total,
        stats.total,
        stats.active,
        stats.completed
    ));
    Ok(output)
}

pub(super) fn todo_toggle(id: &str, completed: bool) -> Result<String, String> {
    let id = resolve_todo_id(id)?;
    let todo = todo_api_handle()
        .toggle(id, completed)
        .map_err(|error| error.to_string())?;
    Ok(format!(
        "TODO {} is now {}.",
        todo.id.short(),
        if todo.completed {
            "completed"
        } else {
            "active"
        }
    ))
}

pub(super) fn todo_rename(id: &str, title: &str) -> Result<String, String> {
    let id = resolve_todo_id(id)?;
    let todo = todo_api_handle()
        .rename(id, title.to_string())
        .map_err(|error| error.to_string())?;
    Ok(format!("Renamed TODO {}: {}", todo.id.short(), todo.title))
}

pub(super) fn todo_remove(id: &str) -> Result<String, String> {
    let id = resolve_todo_id(id)?;
    todo_api_handle()
        .remove(id)
        .map_err(|error| error.to_string())?;
    Ok(format!("Removed TODO {}.", id.short()))
}
