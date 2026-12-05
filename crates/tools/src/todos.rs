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

thread_local! {
	/// The owner of the `todo_*` calls on this thread. `None` outside a turn.
	static TODO_OWNER: RefCell<Option<TodoOwner>> = const { RefCell::new(None) };
}

/// Run `body` with `todo_*` tools scoped to `owner` (a session id) and `label`.
///
/// `None` restores the unscoped, process-wide behaviour, so a direct caller and
/// the tests keep working without inventing a session.
pub fn with_todo_owner<R>(
	owner: Option<&str>,
	label: Option<&str>,
	body: impl FnOnce() -> R,
) -> R {
	struct Reset(Option<TodoOwner>);
	impl Drop for Reset {
		fn drop(&mut self) {
			TODO_OWNER.with(|cell| *cell.borrow_mut() = self.0.take());
		}
	}

	let previous = TODO_OWNER.with(|cell| cell.borrow().clone());
	let next = owner.map(|id| TodoOwner {
		id: id.to_string(),
		label: label.unwrap_or("").to_string(),
	});
	TODO_OWNER.with(|cell| *cell.borrow_mut() = next);
	let _reset = Reset(previous);
	body()
}

fn todo_owner() -> TodoOwner {
	TODO_OWNER
		.with(|cell| cell.borrow().clone())
		.unwrap_or_default()
}

/// The owner filter a call should use: `None` when there is no scope, so callers
/// outside a turn (and the tool tests) still see every item.
fn scope_of(owner: &TodoOwner) -> Option<&str> {
	if owner.id.is_empty() {
		None
	} else {
		Some(owner.id.as_str())
	}
}

/// The process-wide TODO list shared by the `todo_*` tools and the TUI panel.
///
/// Both sides resolve the same instance, so a list the user sees in the TUI is
/// the list these tools mutate. Each item carries an owner (the session id of
/// the turn that created it), and the tools below only ever see the caller's
/// own owner; the UI snapshot carries every group so the pane can label them.
pub(super) fn todo_api_handle() -> &'static TodoApi {
	todo_api()
}

pub(super) fn todo_filter(args: &Value) -> Result<TodoFilter, String> {
	match args.get("filter").and_then(Value::as_str).unwrap_or("all") {
		"all" => Ok(TodoFilter::All),
		"active" => Ok(TodoFilter::Active),
		"completed" => Ok(TodoFilter::Completed),
		other => Err(format!(
			"todo_list: unknown filter '{}' (use all, active, or completed)",
			other
		)),
	}
}

pub(super) fn resolve_todo_id(raw: &str) -> Result<todo::TodoId, String> {
	let owner = todo_owner();
	todo_api_handle()
		.resolve_for(scope_of(&owner), raw)
		.map_err(|error| error.to_string())
}

pub(super) fn todo_add(title: String) -> Result<String, String> {
	let owner = todo_owner();
	let todo = todo_api_handle()
		.add_owned(title, owner.id, owner.label)
		.map_err(|error| error.to_string())?;
	Ok(format!("Added TODO {}: {}", todo.id.short(), todo.title))
}

pub(super) fn todo_list(filter: TodoFilter) -> Result<String, String> {
	let api = todo_api_handle();
	let owner = todo_owner();
	let scope = scope_of(&owner);
	let todos = api.list_for(scope, filter);
	let stats = api.stats_for(scope);
	let mut output = String::new();
	if !owner.label.is_empty() {
		// Naming the owner is what stops a sub-agent's list from reading as the
		// leader's plan (and the reverse).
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
	// Report the filter that produced this list, then the totals for the whole
	// list: a filtered view showing "7 total, 1 active" next to a single row is
	// confusing, so the counts say which scope they describe.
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
		if todo.completed { "completed" } else { "active" }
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