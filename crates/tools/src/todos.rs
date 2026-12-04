use super::*;

/// The process-wide TODO list shared by the `todo_*` tools and the TUI panel.
///
/// Both sides resolve the same instance, so a list the user sees in the TUI is
/// the list these tools mutate. The in-memory store is enough for a session; a
/// SQLite-backed `TodoStore` can replace it once persistence is wired through
/// `crates/store`.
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
	todo_api_handle()
		.resolve(raw)
		.map_err(|error| error.to_string())
}

pub(super) fn todo_add(title: String) -> Result<String, String> {
	let todo = todo_api_handle()
		.add(title)
		.map_err(|error| error.to_string())?;
	Ok(format!("Added TODO {}: {}", todo.id.short(), todo.title))
}

pub(super) fn todo_list(filter: TodoFilter) -> Result<String, String> {
	let api = todo_api_handle();
	let todos = api.list(filter);
	let stats = api.stats();
	let mut output = String::new();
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

