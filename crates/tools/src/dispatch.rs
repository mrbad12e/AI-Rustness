use super::*;

use agents;

/// Execute a registered tool by name with JSON arguments, returning a string result.
///
/// A tool the project's config switched off is refused here as well as removed from
/// the offered list. Two checks, deliberately: the list is built once per turn from
/// the process-wide set, so a call that arrives with the name anyway — a stale
/// transcript replayed after a config change, an MCP alias resolving late — must
/// still be refused rather than run.
pub fn execute_tool(name: &str, args: &Value) -> Result<String, String> {
	if is_tool_disabled(name) {
		return Err(format!(
			"{} is disabled by this project's .agents/config.toml (disabled_tools), so \
			 it cannot run here",
			name
		));
	}
	let result = match name {
		"read_file" => {
			let path = args
				.get("path")
				.and_then(Value::as_str)
				.ok_or("read_file: missing 'path' argument")?;
			read_file(path)
		}
		"read_lines" => {
			let path = args
				.get("path")
				.and_then(Value::as_str)
				.ok_or("read_lines: missing 'path' argument")?;
			let start = positive_usize(&args["start"]).unwrap_or(1);
			let end = positive_usize(&args["end"]);
			read_lines(path, start, end)
		}
		"str_replace" => {
			let path = args
				.get("path")
				.and_then(Value::as_str)
				.ok_or("str_replace: missing 'path' argument")?;
			let old_str = args
				.get("old_str")
				.and_then(Value::as_str)
				.ok_or("str_replace: missing 'old_str' argument")?;
			let new_str = args
				.get("new_str")
				.and_then(Value::as_str)
				.ok_or("str_replace: missing 'new_str' argument")?;
			let replace_all = args
				.get("replace_all")
				.and_then(Value::as_bool)
				.unwrap_or(false);
			str_replace(path, old_str, new_str, replace_all)
		}
		"write_file" => {
			let path = args
				.get("path")
				.and_then(Value::as_str)
				.ok_or("write_file: missing 'path' argument")?;
			let content = args
				.get("content")
				.and_then(Value::as_str)
				.ok_or("write_file: missing 'content' argument")?;
			write_file(path, content)
		}
		"list_dir" => {
			let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
			let recursive = args
				.get("recursive")
				.and_then(Value::as_bool)
				.unwrap_or(false);
			let max_depth = positive_usize(&args["max_depth"]).unwrap_or(8);
			let include_hidden = args
				.get("include_hidden")
				.and_then(Value::as_bool)
				.unwrap_or(false);
			let max_results = positive_usize(&args["max_results"]).unwrap_or(500);
			list_dir(path, recursive, max_depth, include_hidden, max_results)
		}
		"find_files" => {
			let pattern = args
				.get("pattern")
				.and_then(Value::as_str)
				.ok_or("find_files: missing 'pattern' argument")?;
			let base = args.get("base").and_then(Value::as_str).unwrap_or(".");
			let max_results = positive_usize(&args["max_results"]).unwrap_or(500);
			find_files(pattern, base, max_results)
		}
		"grep" => {
			let pattern = args
				.get("pattern")
				.and_then(Value::as_str)
				.ok_or("grep: missing 'pattern' argument")?;
			let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
			let glob_filter = args.get("glob").and_then(Value::as_str);
			let ignore_case = args
				.get("ignore_case")
				.and_then(Value::as_bool)
				.unwrap_or(false);
			let fixed_strings = args
				.get("fixed_strings")
				.and_then(Value::as_bool)
				.unwrap_or(false);
			let max_results = positive_usize(&args["max_results"]).unwrap_or(100);
			grep(pattern, path, glob_filter, ignore_case, fixed_strings, max_results)
		}
		"bash" => {
			let command = args
				.get("command")
				.and_then(Value::as_str)
				.ok_or("bash: missing 'command' argument")?;
			// A long build or test run is the common case for wanting more than
			// the default; the model decides per call, and `command_timeout`
			// keeps the value bounded so a typo cannot stall a turn for hours.
			let timeout = sandbox::command_timeout(positive_usize(&args["timeout_secs"]));
			sandbox::run_command_with_timeout("bash", &["-c", command], timeout)
				.map_err(|e| e.to_string())
		}
		"background_exec" => {
			let command = args
				.get("command")
				.and_then(Value::as_str)
				.ok_or("background_exec: missing 'command' argument")?;
			let log = args
				.get("log")
				.and_then(Value::as_str)
				.ok_or("background_exec: missing 'log' argument")?;
			background::start(command, log)
				.map(|id| background::started_message(&id, log.trim()))
		}
		"background_poll" => {
			let id = args.get("id").and_then(Value::as_str).unwrap_or("");
			background::poll(id)
		}
		"background_kill" => {
			let id = args
				.get("id")
				.and_then(Value::as_str)
				.ok_or("background_kill: missing 'id' argument")?;
			background::kill(id)
		}
		"request_access" => {
			// A network grant has no path, so it is checked first: the same
			// tool asks for either a directory or the namespace, and a model
			// that asked for the network must never be told its 'path' is
			// missing.
			if args.get("network").and_then(Value::as_bool).unwrap_or(false) {
				sandbox::add_access_grant(permissions::AccessGrant::network());
				return Ok("network access is granted; commands run from this session can reach the network now. \
				A one-turn approval ends with this turn, a session approval is kept on resume, and a \
				project approval is kept for every session in this directory."
					.to_string());
			}
			let path = args
				.get("path")
				.and_then(Value::as_str)
				.ok_or("request_access: missing 'path' argument (pass network: true to ask for network access instead)")?;
			let access = args.get("access").and_then(Value::as_str).unwrap_or("read");
			let write = match access {
				"read" => false,
				"write" => true,
				other => {
					return Err(format!(
						"request_access: 'access' must be 'read' or 'write', got '{other}'"
					));
				}
			};
			let grant = sandbox::grant_directory(path, write)?;
			let message = format!(
				"{} access to {} is granted; bash can use it now. A one-turn approval ends with this turn, a session approval is kept on resume, and a project approval is kept for every session in this directory.",
				grant.mode_label(),
				grant.path
			);
			sandbox::add_access_grant(grant);
			Ok(message)
		}
		"web_search" => {
			let query = args
				.get("query")
				.and_then(Value::as_str)
				.ok_or("web_search: missing 'query' argument")?;
			let max_results = positive_usize(&args["max_results"]).unwrap_or(5);
			web_search(query, max_results)
		}
		"web_fetch" => {
			let url = args
				.get("url")
				.and_then(Value::as_str)
				.ok_or("web_fetch: missing 'url' argument")?;
			let max_bytes = positive_usize(&args["max_bytes"]).unwrap_or(8192);
			web_fetch(url, max_bytes)
		}
		"todo_add" => {
			let title = args
				.get("title")
				.and_then(Value::as_str)
				.ok_or("todo_add: missing 'title' argument")?;
			todo_add(title.to_string())
		}
		"todo_list" => todo_list(todo_filter(args)?),
		"todo_toggle" => {
			let id = args
				.get("id")
				.and_then(Value::as_str)
				.ok_or("todo_toggle: missing 'id' argument")?;
			let completed = args
				.get("completed")
				.and_then(Value::as_bool)
				.ok_or("todo_toggle: missing 'completed' argument")?;
			todo_toggle(id, completed)
		}
		"todo_rename" => {
			let id = args
				.get("id")
				.and_then(Value::as_str)
				.ok_or("todo_rename: missing 'id' argument")?;
			let title = args
				.get("title")
				.and_then(Value::as_str)
				.ok_or("todo_rename: missing 'title' argument")?;
			todo_rename(id, title)
		}
		"todo_remove" => {
			let id = args
				.get("id")
				.and_then(Value::as_str)
				.ok_or("todo_remove: missing 'id' argument")?;
			todo_remove(id)
		}
		"decision_ask" => decision_ask(args),
		"multiple_ask" => multiple_ask(args),
		"decision_list" => decision_list(args),
		"recall" => {
			let query = args
				.get("query")
				.and_then(Value::as_str)
				.ok_or("recall: missing 'query' argument")?;
			let limit = positive_usize(&args["limit"]).unwrap_or(8);
			recall(query, limit)
		}
		"note_add" => {
			let body = args
				.get("body")
				.and_then(Value::as_str)
				.ok_or("note_add: missing 'body' argument")?;
			let kind = args.get("kind").and_then(Value::as_str).unwrap_or("fact");
			let subject = args.get("subject").and_then(Value::as_str).unwrap_or("");
			note_add(kind, body, subject)
		}
		"note_search" => {
			let query = args
				.get("query")
				.and_then(Value::as_str)
				.ok_or("note_search: missing 'query' argument")?;
			let limit = positive_usize(&args["limit"]).unwrap_or(10);
			let scope = match args.get("scope").and_then(Value::as_str) {
				None | Some("all") => NoteSearchScope::All,
				Some("run") => NoteSearchScope::Run,
				Some(other) => {
					return Err(format!(
						"note_search: 'scope' must be 'all' or 'run', got '{other}'"
					));
				}
			};
			note_search(query, limit, scope)
		}
		"memory_add" => {
			let body = args
				.get("body")
				.and_then(Value::as_str)
				.ok_or("memory_add: missing 'body' argument")?;
			let kind = args.get("kind").and_then(Value::as_str).unwrap_or("fact");
			let scope = args.get("scope").and_then(Value::as_str).unwrap_or("global");
			let subject = args.get("subject").and_then(Value::as_str).unwrap_or("");
			memory_add(scope, kind, body, subject)
		}
		"memory_search" => {
			let query = args
				.get("query")
				.and_then(Value::as_str)
				.ok_or("memory_search: missing 'query' argument")?;
			let limit = positive_usize(&args["limit"]).unwrap_or(10);
			memory_search(query, limit)
		}
		"list_subagents" => agents::AgentStore::open()
			.and_then(|store| store.list())
			.map(|agents| render_subagent_list(&agents))
			.map_err(|e| format!("list_subagents: {e}")),
		_ => Err(format!("unknown tool: {}", name)),
	};
	result
		.map(clip_tool_output)
		.map_err(clip_tool_output)
}

/// Renders the installed agents as the `list_subagents` result.
///
/// Split out from the dispatch arm so the exact wording — including the
/// empty-install case and the `-` placeholders for an agent with no preferred
/// model or provider — is testable without a filesystem: `agents::Agent` can be
/// built in memory, while `AgentStore::open()` needs `$HOME`.
pub fn render_subagent_list(agents: &[agents::Agent]) -> String {
	if agents.is_empty() {
		return "No sub-agents installed.".to_string();
	}
	let mut lines = String::from(
		"Sub-agents installed for this harness (newest first). Delegate with the \
		 `subagent` tool's `agent` argument:\n",
	);
	for agent in agents {
		lines.push_str(&format!(
			"- {} — {} (model: {}, provider: {})\n",
			agent.name,
			agent.description,
			agent.model.as_deref().unwrap_or("-"),
			agent.provider.as_deref().unwrap_or("-"),
		));
	}
	lines
}

/// Keeps a single result from exhausting the context window. The head and tail
/// are preserved because the beginning usually names the problem and the end
/// usually carries the error or the most recent output.
///
/// `pub` so `crates/mcp` can clip `tools/call` output identically before the
/// model sees it — this crate boundary is the only reason it is not `pub(crate)`.
pub fn clip_tool_output(text: String) -> String {
	let total = text.chars().count();
	if total <= MAX_TOOL_OUTPUT_CHARS {
		return text;
	}
	let head_end = text
		.char_indices()
		.nth(TOOL_OUTPUT_HEAD_CHARS)
		.map_or(text.len(), |(index, _)| index);
	let tail_start = text
		.char_indices()
		.rev()
		.nth(TOOL_OUTPUT_TAIL_CHARS - 1)
		.map_or(0, |(index, _)| index);
	if tail_start <= head_end {
		return text;
	}
	let omitted = total - TOOL_OUTPUT_HEAD_CHARS - TOOL_OUTPUT_TAIL_CHARS;
	format!(
		"{}\n\n[tool output truncated: {} characters omitted; showing the first {} and the last {}]\n\n{}",
		&text[..head_end],
		omitted,
		TOOL_OUTPUT_HEAD_CHARS,
		TOOL_OUTPUT_TAIL_CHARS,
		&text[tail_start..]
	)
}

pub(super) fn positive_usize(value: &Value) -> Option<usize> {
	value.as_u64().map(|n| n as usize).filter(|n| *n > 0)
}


