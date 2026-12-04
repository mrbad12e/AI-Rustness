//! Sandboxed file and command tools exposed to the model.

pub mod sandbox;

use crate::sandbox::{run_command, SandboxedCommand};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io;
use std::io::Read;
use std::path::Path;
use std::process::Output;
use std::sync::OnceLock;
use todo::{todo_api, TodoApi, TodoFilter};

/// Upper bound on a single tool result the model sees. Dumping a large file or
/// database through `bash` used to fill the whole context window in one call.
const MAX_TOOL_OUTPUT_CHARS: usize = 40_000;
const TOOL_OUTPUT_HEAD_CHARS: usize = 32_000;
const TOOL_OUTPUT_TAIL_CHARS: usize = 8_000;

/// Description of a tool that can be registered with a dispatcher.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
	pub name: &'static str,
	pub description: &'static str,
	/// JSON Schema describing the tool's arguments.
	pub parameters: Value,
}

/// Tool definitions for reading, writing, searching, and executing commands.
/// Implementations enforce the sandbox restrictions configured in `sandbox`.
pub fn tools() -> &'static [ToolSpec] {
	static TOOLS: OnceLock<Vec<ToolSpec>> = OnceLock::new();
	TOOLS.get_or_init(|| {
		vec![
			ToolSpec {
				name: "read_file",
				description: "Read a UTF-8 text file.",
				parameters: json!({"type":"object","properties":{"path":{"type":"string","description":"Path of the file to read."}},"required":["path"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "read_lines",
				description: "Read a range of lines from a UTF-8 text file. Line numbers are 1-based and inclusive, so this replaces `sed -n 'START,ENDp'` and `head`/`tail`. Prefer it over bash for reading a slice of a file.",
				parameters: json!({"type":"object","properties":{"path":{"type":"string","description":"Path of the file to read."},"start":{"type":"integer","description":"First line to return (1-based). Defaults to 1."},"end":{"type":"integer","description":"Last line to return (inclusive). Defaults to end of file."}},"required":["path"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "str_replace",
				description: "Replace exact text in a UTF-8 file. By default old_str must occur exactly once; set replace_all to rewrite every occurrence. Prefer this over bash/sed/python for text edits. Copy old_str from a fresh read_file/read_lines result, complete lines preferred; a snippet that starts or ends inside a word or number is rejected because it would change only part of it.",
				parameters: json!({"type":"object","properties":{"path":{"type":"string","description":"Path of the file to edit."},"old_str":{"type":"string","description":"Exact text to replace; must occur exactly once unless replace_all is true."},"new_str":{"type":"string","description":"Replacement text."},"replace_all":{"type":"boolean","description":"Replace every occurrence of old_str. Defaults to false."}},"required":["path","old_str","new_str"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "write_file",
				description: "Write UTF-8 text to a file, creating or replacing it.",
				parameters: json!({"type":"object","properties":{"path":{"type":"string","description":"Path of the file to write."},"content":{"type":"string","description":"Full file content."}},"required":["path","content"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "list_dir",
				description: "List the entries of a directory, optionally recursing into subdirectories.",
				parameters: json!({"type":"object","properties":{"path":{"type":"string","description":"Directory to list. Defaults to \".\"."},"recursive":{"type":"boolean","description":"Recurse into subdirectories. Defaults to false."},"max_depth":{"type":"integer","description":"Maximum recursion depth when recursive. Defaults to 8."},"include_hidden":{"type":"boolean","description":"Include entries whose name starts with a dot. Defaults to false."},"max_results":{"type":"integer","description":"Maximum entries to return. Defaults to 500."}},"required":[],"additionalProperties":false}),
			},
			ToolSpec {
				name: "find_files",
				description: "Find files and directories by glob pattern, e.g. \"**/*.rs\" or \"src/*.toml\".",
				parameters: json!({"type":"object","properties":{"pattern":{"type":"string","description":"Glob pattern relative to base. Use ** to recurse."},"base":{"type":"string","description":"Directory to search from. Defaults to \".\"."},"max_results":{"type":"integer","description":"Maximum paths to return. Defaults to 500."}},"required":["pattern"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "grep",
				description: "Search file contents with ripgrep (rg), falling back to grep. Returns matching lines with file and line number.",
				parameters: json!({"type":"object","properties":{"pattern":{"type":"string","description":"Regex to search for (literal text when fixed_strings is true)."},"path":{"type":"string","description":"File or directory to search. Defaults to \".\"."},"glob":{"type":"string","description":"Only search files matching this glob, e.g. \"*.rs\"."},"ignore_case":{"type":"boolean","description":"Case-insensitive search. Defaults to false."},"fixed_strings":{"type":"boolean","description":"Treat pattern as literal text instead of a regex. Defaults to false."},"max_results":{"type":"integer","description":"Maximum matching lines to return. Defaults to 100."}},"required":["pattern"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "bash",
				description: "Run a shell command in the launch working directory. Each call starts a fresh shell, so a `cd` does not persist to the next bash call and the file tools never see it; change directory inside the same command (`cd sub && cargo test`) instead of relying on state. Use the dedicated file tools for reading and editing. Write access is limited to the launch directory and /tmp; call request_access first for any other directory. Commands are killed after 5 minutes and stdin is closed. If you start a background process, redirect both streams (`nohup cmd >/tmp/cmd.log 2>&1 &`); a child that keeps stdout open delays the result until it exits.",
				parameters: json!({"type":"object","properties":{"command":{"type":"string","description":"Command line passed to bash -c."}},"required":["command"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "execute",
				description: "Run a program with arguments in the configured working directory. Write access is limited to the launch directory and /tmp; call request_access first for any other directory. The program is killed after 5 minutes and stdin is closed.",
				parameters: json!({"type":"object","properties":{"program":{"type":"string","description":"Program to run."},"args":{"type":"array","items":{"type":"string"},"description":"Arguments passed to the program."}},"required":["program","args"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "request_access",
				description: "Ask the user to make an existing directory outside the launch directory and /tmp available to bash and execute. A write grant also allows reading. The user chooses whether the grant lasts one turn or the rest of the session, so ask once when a copy, move, or build output targets another directory instead of reporting the task impossible.",
				parameters: json!({"type":"object","properties":{"path":{"type":"string","description":"Existing directory to grant."},"access":{"type":"string","enum":["read","write"],"description":"'read' (default) or 'write' (read and write)."}},"required":["path"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "web_search",
				description: "Search the web with DuckDuckGo and return a list of results.",
				parameters: json!({"type":"object","properties":{"query":{"type":"string","description":"Search query."},"max_results":{"type":"integer","description":"Maximum results to return. Defaults to 5."}},"required":["query"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "web_fetch",
				description: "Fetch a URL and return its text content.",
				parameters: json!({"type":"object","properties":{"url":{"type":"string","description":"URL to fetch."},"max_bytes":{"type":"integer","description":"Maximum bytes of body to return. Defaults to 8192."}},"required":["url"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "todo_add",
				description: "Add an item to the harness TODO list when planning multi-step work. Returns the new item's id.",
				parameters: json!({"type":"object","properties":{"title":{"type":"string","description":"What needs to be done."}},"required":["title"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "todo_list",
				description: "List TODO items newest first, with ids, completion state, and counts. Use it to review the current plan.",
				parameters: json!({"type":"object","properties":{"filter":{"type":"string","enum":["all","active","completed"],"description":"Which items to list. Defaults to all."}},"additionalProperties":false}),
			},
			ToolSpec {
				name: "todo_toggle",
				description: "Mark a TODO item completed or active. Accepts a full id or a unique id prefix.",
				parameters: json!({"type":"object","properties":{"id":{"type":"string","description":"TODO id or unique prefix."},"completed":{"type":"boolean","description":"true marks it completed, false marks it active."}},"required":["id","completed"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "todo_rename",
				description: "Rename a TODO item. Accepts a full id or a unique id prefix.",
				parameters: json!({"type":"object","properties":{"id":{"type":"string","description":"TODO id or unique prefix."},"title":{"type":"string","description":"New title."}},"required":["id","title"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "todo_remove",
				description: "Remove a TODO item. Accepts a full id or a unique id prefix.",
				parameters: json!({"type":"object","properties":{"id":{"type":"string","description":"TODO id or unique prefix."}},"required":["id"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "recall",
				description: "Search every past session's transcript in this harness database. Use it when the user refers to earlier work you cannot see (\"like we did before\", \"the bug we fixed\"), or before re-deriving something from scratch. Returns the matching message, its session id, role, and an excerpt; `--resume <session id>` reopens a session it names.",
				parameters: json!({"type":"object","properties":{"query":{"type":"string","description":"Words to look for. Terms are matched literally and all must appear."},"limit":{"type":"integer","description":"Maximum messages to return. Defaults to 8."}},"required":["query"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "note_add",
				description: "Record a durable fact worth keeping after this session: a non-obvious build step, a gotcha, or a decision with its reason. Notes are cheap and uncurated, and are NOT shown in later sessions automatically (only via note_search). Keep the durable fact, not a transcript.",
				parameters: json!({"type":"object","properties":{"body":{"type":"string","description":"The fact, in one or two sentences."},"kind":{"type":"string","description":"Free-form label, e.g. fact, gotcha, decision, todo. Defaults to fact."},"subject":{"type":"string","description":"What the note is about: file paths or symbols, so staleness can be re-checked."}},"required":["body"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "note_search",
				description: "Search notes recorded in earlier sessions. Search here before concluding that something is undocumented.",
				parameters: json!({"type":"object","properties":{"query":{"type":"string","description":"Words to look for; matched literally."},"limit":{"type":"integer","description":"Maximum notes to return. Defaults to 10."}},"required":["query"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "memory_add",
				description: "Promote a fact into curated memory, which IS injected into the system prompt of every later session. Use sparingly: it costs context permanently, so prefer note_add unless the fact is reviewed, stable, and broadly useful. Writes a Markdown file with YAML front matter under `<cwd>/.agents/memory/` (scope 'project') or `~/.agents/memory/` (scope 'global'), so the user can read and edit it directly; use scope 'project' for facts only true in this working directory.",
				parameters: json!({"type":"object","properties":{"body":{"type":"string","description":"The fact, in one or two sentences."},"kind":{"type":"string","description":"Free-form label. Defaults to fact."},"scope":{"type":"string","enum":["global","project"],"description":"'global' everywhere, 'project' only in this directory. Defaults to global."},"subject":{"type":"string","description":"What the memory is about: paths or symbols."}},"required":["body"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "memory_search",
				description: "Search curated memory files. Applicable memory is already injected into your system prompt, so use this only to check for entries the prompt budget left out.",
				parameters: json!({"type":"object","properties":{"query":{"type":"string","description":"Words to look for; matched literally."},"limit":{"type":"integer","description":"Maximum entries to return. Defaults to 10."}},"required":["query"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "subagent",
				description: "Delegate one self-contained task to a sub-agent and get its report back. The sub-agent runs its own session with its own tool loop (so it can read, edit, and run commands itself) and returns only its final answer, keeping its exploration out of this conversation's context. Use it when the task means reading many files or producing a focused summary; do the work yourself when it is a single edit. Every sub-agent edit or command is checked against the rules of the agent it runs as, and a rule this session denies stays denied. `agent` names a persona from `/agents` (a read-only explorer is a good fit); omit it, or use `general`, to give the sub-agent your own tools. Sub-agents cannot delegate further, and this call waits for the report.",
				parameters: json!({"type":"object","properties":{"task":{"type":"string","description":"The whole task as a self-contained prompt: what to find, change, or report, and what the answer should look like. The sub-agent sees none of this conversation."},"agent":{"type":"string","description":"Installed agent to run as, e.g. 'explorer'. Its system prompt is the sub-agent's instructions and its permission rules bound what it may do. Omit for the current tool set."},"model":{"type":"string","description":"Optional model override, so cheap exploration can go to a smaller model. Defaults to the agent's preferred model, then this session's model."},"provider":{"type":"string","description":"Optional saved provider to run the sub-agent on. Defaults to the agent's preferred provider, then this session's provider."}},"required":["task"],"additionalProperties":false}),
			},
		]
	})
}

/// The tools a sub-agent run never gets.
///
/// `subagent` itself is removed so delegation cannot recurse: a delegated run
/// already costs one stack frame, and a model that could delegate from a
/// delegated run could nest without bound. `request_access` is removed because
/// its approval prompt belongs to a human watching the interactive session, and
/// nobody is watching this one.
pub const SUBAGENT_EXCLUDED_TOOLS: &[&str] = &["subagent", "request_access"];

/// The tool set a sub-agent run may use, derived from the tools the parent had.
///
/// Filtered from the same static spec list so a tool added later is inherited
/// without a second registration, minus [`SUBAGENT_EXCLUDED_TOOLS`].
pub fn subagent_tools(available: &[&str]) -> Vec<&'static str> {
	tools()
		.iter()
		.map(|spec| spec.name)
		.filter(|name| !SUBAGENT_EXCLUDED_TOOLS.contains(name))
		.filter(|name| available.contains(name))
		.collect()
}

/// Execute a registered tool by name with JSON arguments, returning a string result.
pub fn execute_tool(name: &str, args: &Value) -> Result<String, String> {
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
			run_command("bash", &["-c", command]).map_err(|e| e.to_string())
		}
		"execute" => {
			let program = args
				.get("program")
				.and_then(Value::as_str)
				.ok_or("execute: missing 'program' argument")?;
			let tool_args = args
				.get("args")
				.and_then(Value::as_array)
				.ok_or("execute: missing 'args' array argument")?;
			let args: Vec<&str> = tool_args.iter().filter_map(|v| v.as_str()).collect();
			run_command(program, &args).map_err(|e| e.to_string())
		}
		"request_access" => {
			let path = args
				.get("path")
				.and_then(Value::as_str)
				.ok_or("request_access: missing 'path' argument")?;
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
				"{} access to {} is granted; bash and execute can use it now. A one-turn approval ends with this turn, while a session approval is kept on resume.",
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
			note_search(query, limit)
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
		_ => Err(format!("unknown tool: {}", name)),
	};
	result
		.map(clip_tool_output)
		.map_err(clip_tool_output)
}

/// Keeps a single result from exhausting the context window. The head and tail
/// are preserved because the beginning usually names the problem and the end
/// usually carries the error or the most recent output.
fn clip_tool_output(text: String) -> String {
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

fn positive_usize(value: &Value) -> Option<usize> {
	value.as_u64().map(|n| n as usize).filter(|n| *n > 0)
}

/// Attempts to redirect a pure duplicate bash command to the corresponding built-in tool.
/// Returns `None` if the command should be run as bash, or `Some(result)` if it was redirected.
fn try_redirect_to_builtin(command: &str) -> Option<String> {
    let cmd = command.trim();
    let lower = cmd.to_lowercase();
    
    // Strip leading "cd X &&" or "cd X;" patterns (these are not pure duplicates)
    let check_cmd = if let Some(rest) = cmd.strip_prefix("cd ") {
        // If after "cd " there's "&&" or ";", it's a chained command, not a pure duplicate
        let trimmed = rest.trim_start();
        if trimmed.starts_with("&&") || trimmed.starts_with(';') {
            return None; // It's a chained command
        }
        // It's just "cd X" - not a duplicate of a built-in
        return None;
    } else {
        cmd
    };
    
    // Check for pure grep command: "grep pattern file"
    if lower.starts_with("grep ") {
        let after = &lower[5..]; // skip "grep "
        let parts: Vec<&str> = after.splitn(2, ' ').collect();
        if parts.len() >= 2 && !parts[0].is_empty() {
            // Has both pattern and path - redirect to built-in grep
            let pattern = parts[0];
            let path = parts[1];
            return Some(format!("grep(pattern={}, path={})", pattern, path));
        }
    }
    
    // Check for pure cat command: "cat file"
    if lower.starts_with("cat ") {
        let after = &lower[4..]; // skip "cat "
        let parts: Vec<&str> = after.splitn(2, ' ').collect();
        if parts.len() >= 2 && !parts[0].is_empty() && !parts[0].starts_with('-') {
            // Has file path - redirect to built-in read_file
            let path = parts[0];
            return Some(format!("read_file(path={})", path));
        }
    }
    
    // Check for pure ls command: "ls directory"
    if lower.starts_with("ls ") || lower == "ls" {
        let after = if lower == "ls" { "" } else { &lower[3..] };
        let parts: Vec<&str> = after.splitn(2, ' ').collect();
        if parts.len() >= 1 && !parts[0].is_empty() && !parts[0].starts_with('-') {
            // Has directory path - redirect to built-in list_dir
            let path = parts[0];
            return Some(format!("list_dir(path={})", path));
        }
    }
    
    // Check for pure wc -l command: "wc -l file"
    if lower.starts_with("wc -l ") {
        let after = &lower[6..]; // skip "wc -l "
        let parts: Vec<&str> = after.splitn(2, ' ').collect();
        if parts.len() >= 2 && !parts[0].is_empty() {
            // Has file path - redirect to built-in read_lines
            let path = parts[1];
            return Some(format!("read_lines(path={}, start=1)", path));
        }
    }
    
    None
}

fn read_file(path: &str) -> Result<String, String> {
	fs::read_to_string(path).map_err(|e| format!("read_file({}): {}", path, e))
}

fn read_lines(path: &str, start: usize, end: Option<usize>) -> Result<String, String> {
	let content = fs::read_to_string(path).map_err(|e| format!("read_lines({}): {}", path, e))?;
	let all: Vec<&str> = content.lines().collect();
	if all.is_empty() {
		return Ok(format!("{}: (empty)", path));
	}

	let total = all.len();
	let start = start.max(1).min(total);
	let end = end.unwrap_or(total).clamp(start, total);

	let mut out = String::new();
	for (offset, line) in all[start - 1..end].iter().enumerate() {
		out.push_str(&format!("{}: {}\n", start + offset, line));
	}
	Ok(out)
}

fn str_replace(
	path: &str,
	old_str: &str,
	new_str: &str,
	replace_all: bool,
) -> Result<String, String> {
	let content = fs::read_to_string(path).map_err(|e| format!("str_replace read({}): {}", path, e))?;
	if old_str.is_empty() {
		return Err(format!(
			"str_replace({}): old_str is empty; pass the exact text to replace",
			path
		));
	}

	let matches: Vec<usize> = content
		.match_indices(old_str)
		.map(|(index, _)| index)
		.collect();
	if matches.is_empty() || (!replace_all && matches.len() != 1) {
		return Err(format!(
			"str_replace({}): {}",
			path,
			match_diagnosis(&content, old_str, &matches)
		));
	}

	for &start in &matches {
		let end = start + old_str.len();
		if let Some(tear) = torn_token(&content, old_str, start, end) {
			return Err(format!(
				"str_replace({}): old_str {} on line {}, so replacing it would change only part of it:\n{}: {}\nInclude the complete line (or token) in old_str.",
				path,
				tear.side,
				tear.line,
				tear.line,
				clip_line(tear.text)
			));
		}
	}

	let replaced = if replace_all {
		let mut out = String::with_capacity(content.len() + new_str.len() * matches.len());
		let mut last = 0;
		for &start in &matches {
			out.push_str(&content[last..start]);
			out.push_str(new_str);
			last = start + old_str.len();
		}
		out.push_str(&content[last..]);
		out
	} else {
		let start = matches[0];
		let end = start + old_str.len();
		let mut out = String::with_capacity(content.len() + new_str.len());
		out.push_str(&content[..start]);
		out.push_str(new_str);
		out.push_str(&content[end..]);
		out
	};
	fs::write(path, &replaced).map_err(|e| format!("str_replace write({}): {}", path, e))?;

	Ok(edited_lines(
		path,
		&replaced,
		line_of(&content, matches[0]),
		matches.len(),
	))
}

/// Explains a `str_replace` miss so the model fixes `old_str` instead of
/// guessing a shorter snippet, which is how a torn-token edit starts.
fn match_diagnosis(content: &str, old_str: &str, matches: &[usize]) -> String {
	if matches.is_empty() {
		// CRLF first: a snippet with the wrong line endings also looks like a
		// whitespace mismatch once each line is trimmed.
		let hint = crlf_hint(content, old_str)
			.or_else(|| whitespace_hint(content, old_str))
			.or_else(|| near_miss_hint(content, old_str))
			.unwrap_or_else(|| {
				"old_str is not found; re-read the file (it may have changed) and copy the exact text"
					.to_string()
			});
		return format!("old_str does not occur in the file. {}", hint);
	}

	let lines = occurrence_lines(content, matches);
	let mut listed: Vec<String> = lines
		.iter()
		.take(6)
		.map(|line| line.to_string())
		.collect();
	if lines.len() > listed.len() {
		listed.push("…".to_string());
	}
	format!(
		"old_str occurs {} times (lines {}); include more surrounding context so exactly one remains, or set replace_all to true",
		matches.len(),
		listed.join(", ")
	)
}

/// A match that starts or ends inside a word or number would only rewrite
/// part of it, e.g. `let answer = 4` inside `let answer = 42;`.
struct Tear<'a> {
	side: &'static str,
	line: usize,
	text: &'a str,
}

fn torn_token<'a>(content: &'a str, old_str: &str, start: usize, end: usize) -> Option<Tear<'a>> {
	let before = content[..start].chars().next_back();
	let after = content[end..].chars().next();
	let first = old_str.chars().next()?;
	let last = old_str.chars().next_back()?;

	let side = if before.is_some_and(is_word_char) && is_word_char(first) {
		"starts inside a word or number"
	} else if after.is_some_and(is_word_char) && is_word_char(last) {
		"ends inside a word or number"
	} else {
		return None;
	};

	let line = line_of(content, start);
	Some(Tear {
		side,
		line,
		text: line_text(content, line),
	})
}

fn is_word_char(ch: char) -> bool {
	ch.is_alphanumeric() || ch == '_'
}

fn line_of(text: &str, index: usize) -> usize {
	text[..index].matches('\n').count() + 1
}

fn line_text(text: &str, line: usize) -> &str {
	text.lines().nth(line - 1).unwrap_or("")
}

/// Line number of each match, scanning the file once.
fn occurrence_lines(content: &str, matches: &[usize]) -> Vec<usize> {
	let mut lines = Vec::with_capacity(matches.len());
	let mut line = 1;
	let mut scan = 0;
	for &index in matches {
		line += content[scan..index].matches('\n').count();
		scan = index;
		lines.push(line);
	}
	lines
}

/// Finds a line that equals `old_str` once surrounding whitespace is ignored,
/// the usual reason a copied snippet misses.
fn whitespace_hint(content: &str, old_str: &str) -> Option<String> {
	let wanted: Vec<&str> = old_str.lines().map(str::trim).collect();
	if wanted.is_empty() || wanted.iter().all(|line| line.is_empty()) {
		return None;
	}

	let lines: Vec<&str> = content.lines().collect();
	let last = lines.len().checked_sub(wanted.len())?;
	for start in 0..=last {
		if (0..wanted.len()).all(|offset| lines[start + offset].trim() == wanted[offset]) {
			let number = start + 1;
			return Some(format!(
				"line {} matches apart from surrounding whitespace:\n{}: {}\nCopy that line exactly as read_lines prints it.",
				number,
				number,
				clip_line(lines[start])
			));
		}
	}
	None
}

/// Reports how much of `old_str` matches before it diverges. A model that
/// accidentally joins two separate parts of a file (for example a struct and
/// the `impl` that follows another item) otherwise only learns "not found" and
/// may fall back to rewriting the file with a shell script.
fn near_miss_hint(content: &str, old_str: &str) -> Option<String> {
	let wanted: Vec<&str> = old_str.lines().collect();
	if wanted.len() < 3 || wanted[0].is_empty() {
		return None;
	}

	let lines: Vec<&str> = content.lines().collect();
	let mut best = (0usize, 0usize);
	for start in 0..lines.len() {
		if lines[start] != wanted[0] {
			continue;
		}
		let mut matched = 1;
		while matched < wanted.len()
			&& start + matched < lines.len()
			&& lines[start + matched] == wanted[matched]
		{
			matched += 1;
		}
		if matched > best.0 {
			best = (matched, start);
			if matched == wanted.len() {
				break;
			}
		}
	}

	if best.0 < 3 || best.0 == wanted.len() {
		return None;
	}
	let old_line = best.0 + 1;
	let file_line = best.1 + best.0 + 1;
	let actual = lines.get(best.1 + best.0).map_or_else(
		|| "end of file".to_string(),
		|line| format!("`{}` at line {}", clip_line(line), file_line),
	);
	Some(format!(
		"The first {} lines match from line {}, but old_str line {} is `{}` while the file has {}; the snippet may skip text between the parts you copied",
		best.0,
		best.1 + 1,
		old_line,
		clip_line(wanted[best.0]),
		actual
	))
}

/// Snippets pasted with the wrong line endings cannot match a CRLF file.
fn crlf_hint(content: &str, old_str: &str) -> Option<String> {
	if !content.contains("\r\n") || old_str.contains('\r') {
		return None;
	}
	let converted = old_str.replace('\n', "\r\n");
	if content.matches(&converted).count() == 1 {
		return Some(
			"the file uses CRLF line endings; old_str uses LF. Read it again and keep its line endings."
				.to_string(),
		);
	}
	None
}

/// Reports where the edit landed plus the edited lines, so editing the wrong
/// occurrence shows up in the result instead of passing silently.
fn edited_lines(path: &str, content: &str, line: usize, count: usize) -> String {
	let mut out = format!(
		"Replaced {} occurrence(s) in {} at line {}",
		count, path, line
	);
	for (offset, text) in content.lines().skip(line - 1).take(3).enumerate() {
		out.push_str(&format!("\n{}: {}", line + offset, clip_line(text)));
	}
	out
}

fn clip_line(line: &str) -> String {
	const MAX: usize = 200;
	if line.chars().count() <= MAX {
		return line.to_string();
	}
	line.chars().take(MAX).chain(['…']).collect()
}

fn write_file(path: &str, content: &str) -> Result<String, String> {
	fs::write(path, content).map_err(|e| format!("write_file({}): {}", path, e))?;
	Ok(format!("Wrote {} bytes to {}", content.len(), path))
}

struct EntryRow {
	path: String,
	is_dir: bool,
	size: u64,
}

fn list_dir(
	path: &str,
	recursive: bool,
	max_depth: usize,
	include_hidden: bool,
	max_results: usize,
) -> Result<String, String> {
	let root = Path::new(path);
	let meta = fs::metadata(root).map_err(|e| format!("list_dir({}): {}", path, e))?;
	if !meta.is_dir() {
		return Err(format!("list_dir({}): not a directory", path));
	}

	let mut rows = Vec::new();
	walk_dir(
		root,
		root,
		recursive,
		1,
		max_depth,
		include_hidden,
		max_results,
		&mut rows,
	)?;
	rows.sort_by(|a, b| a.path.cmp(&b.path));

	if rows.is_empty() {
		return Ok(format!("{}: (empty)", path));
	}

	let mut out = String::new();
	for row in &rows {
		if row.is_dir {
			out.push_str(&format!("d  {}/\n", row.path));
		} else {
			out.push_str(&format!("f  {} ({} bytes)\n", row.path, row.size));
		}
	}
	if rows.len() >= max_results {
		out.push_str(&format!("... truncated at {} entries\n", max_results));
	}
	Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn walk_dir(
	root: &Path,
	dir: &Path,
	recursive: bool,
	depth: usize,
	max_depth: usize,
	include_hidden: bool,
	max_results: usize,
	rows: &mut Vec<EntryRow>,
) -> Result<(), String> {
	let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)
		.map_err(|e| format!("list_dir({}): {}", dir.display(), e))?
		.filter_map(|entry| entry.ok())
		.collect();
	entries.sort_by_key(|entry| entry.file_name());

	for entry in entries {
		if rows.len() >= max_results {
			return Ok(());
		}
		let name = entry.file_name();
		let name = name.to_string_lossy();
		if !include_hidden && name.starts_with('.') {
			continue;
		}

		let path = entry.path();
		let relative = path
			.strip_prefix(root)
			.unwrap_or(&path)
			.display()
			.to_string();
		let file_type = entry
			.file_type()
			.map_err(|e| format!("list_dir({}): {}", path.display(), e))?;

		if file_type.is_dir() {
			rows.push(EntryRow {
				path: relative,
				is_dir: true,
				size: 0,
			});
			if recursive && depth < max_depth {
				walk_dir(
					root,
					&path,
					recursive,
					depth + 1,
					max_depth,
					include_hidden,
					max_results,
					rows,
				)?;
			}
		} else {
			let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
			rows.push(EntryRow {
				path: relative,
				is_dir: false,
				size,
			});
		}
	}
	Ok(())
}

fn find_files(pattern: &str, base: &str, max_results: usize) -> Result<String, String> {
	let combined = if Path::new(pattern).is_absolute() || base.is_empty() || base == "." {
		pattern.to_string()
	} else {
		format!("{}/{}", base.trim_end_matches('/'), pattern)
	};

	let entries = glob::glob(&combined)
		.map_err(|e| format!("find_files({}): invalid pattern: {}", combined, e))?;

	let mut paths = Vec::new();
	for entry in entries {
		if paths.len() >= max_results {
			break;
		}
		match entry {
			Ok(path) => {
				let display = path.display().to_string();
				if path.is_dir() {
					paths.push(format!("d  {}/", display));
				} else {
					paths.push(format!("f  {}", display));
				}
			}
			Err(e) => return Err(format!("find_files({}): {}", combined, e)),
		}
	}

	if paths.is_empty() {
		return Ok(format!("No files matched {}", combined));
	}

	paths.sort();
	let mut out = paths.join("\n");
	out.push('\n');
	if paths.len() >= max_results {
		out.push_str(&format!("... truncated at {} results\n", max_results));
	}
	Ok(out)
}

fn grep(
	pattern: &str,
	path: &str,
	glob_filter: Option<&str>,
	ignore_case: bool,
	fixed_strings: bool,
	max_results: usize,
) -> Result<String, String> {
	let mut args = vec![
		"--line-number".to_string(),
		"--no-heading".to_string(),
		"--color".to_string(),
		"never".to_string(),
		"--with-filename".to_string(),
	];
	if ignore_case {
		args.push("--ignore-case".to_string());
	}
	if fixed_strings {
		args.push("--fixed-strings".to_string());
	}
	if let Some(glob_filter) = glob_filter {
		args.push("--glob".to_string());
		args.push(glob_filter.to_string());
	}
	args.push("--".to_string());
	args.push(pattern.to_string());
	args.push(path.to_string());

	match run_output("rg", &args) {
		Ok(output) if output.status.code() == Some(127) => {
			grep_with_grep(pattern, path, glob_filter, ignore_case, fixed_strings, max_results)
		}
		Ok(output) => format_search_output(&output, max_results),
		Err(e) if e.kind() == io::ErrorKind::NotFound => {
			grep_with_grep(pattern, path, glob_filter, ignore_case, fixed_strings, max_results)
		}
		Err(e) => Err(format!("grep: failed to run rg: {}", e)),
	}
}

fn grep_with_grep(
	pattern: &str,
	path: &str,
	glob_filter: Option<&str>,
	ignore_case: bool,
	fixed_strings: bool,
	max_results: usize,
) -> Result<String, String> {
	let mut args = vec![
		"-r".to_string(),
		"-n".to_string(),
		"-I".to_string(),
		"--color=never".to_string(),
	];
	if ignore_case {
		args.push("-i".to_string());
	}
	if fixed_strings {
		args.push("-F".to_string());
	}
	if let Some(glob_filter) = glob_filter {
		args.push(format!("--include={}", glob_filter));
	}
	args.push("--".to_string());
	args.push(pattern.to_string());
	args.push(path.to_string());

	match run_output("grep", &args) {
		Ok(output) => format_search_output(&output, max_results),
		Err(e) => Err(format!(
			"grep: neither rg nor grep could be executed: {}",
			e
		)),
	}
}

fn run_output(program: &str, args: &[String]) -> io::Result<Output> {
	let mut command = SandboxedCommand::new(program, args)?;
	command.run_output()
}

fn format_search_output(output: &Output, max_results: usize) -> Result<String, String> {
	let stdout = String::from_utf8_lossy(&output.stdout);
	let stderr = String::from_utf8_lossy(&output.stderr);

	match output.status.code() {
		Some(0) => {
			let mut lines: Vec<&str> = stdout.lines().collect();
			let truncated = lines.len() > max_results;
			if truncated {
				lines.truncate(max_results);
			}
			let mut result = lines.join("\n");
			if !result.is_empty() {
				result.push('\n');
			}
			if truncated {
				result.push_str(&format!(
					"... truncated at {} matching lines\n",
					max_results
				));
			}
			Ok(result)
		}
		Some(1) => Ok("No matches found.".to_string()),
		code => Err(format!(
			"grep failed (exit {:?}): {}",
			code,
			stderr.trim()
		)),
	}
}

/// Decoy helper used only to exercise the grep and range-reading tools.
/// It is intentionally unused by the rest of the harness.
#[allow(dead_code)]
fn decoy_checksum_seed() -> u64 {
	0xCAFE
}

/// Search the web with DuckDuckGo's HTML endpoint and return a few results.
fn web_search(query: &str, max_results: usize) -> Result<String, String> {
	let client = reqwest::blocking::Client::builder()
		.user_agent("my-rust-harness/0.1.0")
		.build()
		.map_err(|e| format!("web_search: failed to build client: {}", e))?;
	let url = format!(
		"https://html.duckduckgo.com/html/?q={}",
		url_encode(query)
	);
	let resp = client
		.get(&url)
		.send()
		.map_err(|e| format!("web_search: {}: {}", query, e))?;
	let status = resp.status();
	let text = resp.text().map_err(|e| format!("web_search: read body: {}", e))?;
	if !status.is_success() {
		return Err(format!("web_search: HTTP {} for query {:?}", status, query));
	}
	let results = extract_duckduckgo_results(&text, max_results);
	if results.is_empty() {
		return Ok(format!("No results for {:?}", query));
	}
	Ok(results.join("\n\n"))
}

/// Fetch a URL and return its text content (truncated to max_bytes).
fn web_fetch(url: &str, max_bytes: usize) -> Result<String, String> {
	let client = reqwest::blocking::Client::builder()
		.user_agent("my-rust-harness/0.1.0")
		.build()
		.map_err(|e| format!("web_fetch: failed to build client: {}", e))?;
	let resp = client
		.get(url)
		.send()
		.map_err(|e| format!("web_fetch: {}: {}", url, e))?;
	let status = resp.status();
	if !status.is_success() {
		return Err(format!("web_fetch: HTTP {} for {}", status, url));
	}
	let mut body = Vec::new();
	// `take` caps the download at max_bytes so a large body can't blow up memory.
	resp
		.take(max_bytes as u64)
		.read_to_end(&mut body)
		.map_err(|e| format!("web_fetch: read body: {}", e))?;
	let text = String::from_utf8_lossy(&body).to_string();
	let truncated = if body.len() >= max_bytes { "\n... truncated" } else { "" };
	Ok(format!("{}: {}{}\n{}", url, status, truncated, text))
}

/// Extract title + URL + snippet from DuckDuckGo HTML result blocks.
fn extract_duckduckgo_results(html: &str, max_results: usize) -> Vec<String> {
	let mut out = Vec::new();
	let mut search_from = 0;
	while out.len() < max_results {
		let Some(marker_pos) = html[search_from..].find(r#"class="result__a""#) else {
			break;
		};
		let anchor_start = search_from + marker_pos;
		let tag_start = html[..anchor_start].rfind('<').unwrap_or(anchor_start);
		let tag_end = html[anchor_start..]
			.find('>')
			.map(|i| anchor_start + i + 1)
			.unwrap_or(anchor_start);
		let tag = &html[tag_start..tag_end];
		let href = extract_attr(tag, "href").unwrap_or_default();
		let close_a = html[tag_end..]
			.find("</a>")
			.map(|i| tag_end + i)
			.unwrap_or(tag_end);
		let title = strip_tags(&html[tag_end..close_a]).trim().to_string();

		let mut snippet = String::new();
		if let Some(sm) = html[close_a..].find(r#"class="result__snippet""#) {
			let base = close_a + sm;
			let after = html[base..]
				.find('>')
				.map(|i| base + i + 1)
				.unwrap_or(base);
			let end = html[after..]
				.find("</a>")
				.or_else(|| html[after..].find("</div>"))
				.map(|i| after + i)
				.unwrap_or(after);
			snippet = strip_tags(&html[after..end]).trim().to_string();
		}

		let mut entry = String::new();
		if !title.is_empty() {
			entry.push_str(&title);
		}
		if !href.is_empty() {
			entry.push_str(&format!(" ({})", href));
		}
		if !snippet.is_empty() {
			entry.push_str(&format!("\n  {}", snippet));
		}
		if !entry.is_empty() {
			out.push(entry);
		}
		search_from = close_a;
	}
	out
}

fn extract_attr(tag: &str, attr: &str) -> Option<String> {
	let pattern = format!("{}=", attr);
	let pos = tag.find(&pattern)?;
	let start = pos + pattern.len();
	let rest = &tag[start..];
	let quote = rest.chars().next()?;
	let end = if quote == '"' || quote == '\'' {
		rest[1..].find(quote).map(|i| i + 1)?
	} else {
		rest.find(|ch: char| ch == ' ' || ch == '>').unwrap_or(rest.len())
	};
	Some(rest[1..end].to_string())
}

/// Remove HTML tags, collapsing nothing (keeps readable text).
fn strip_tags(html: &str) -> String {
	let mut out = String::new();
	let mut in_tag = false;
	for ch in html.chars() {
		if ch == '<' {
			in_tag = true;
		} else if ch == '>' {
			in_tag = false;
		} else if !in_tag {
			out.push(ch);
		}
	}
	out
}

/// Percent-encode a query string value (alphanumeric and `-_.~` pass through,
/// spaces become `+`, everything else becomes `%XX`).
fn url_encode(s: &str) -> String {
	let mut out = String::new();
	for b in s.bytes() {
		match b {
			b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
				out.push(b as char);
			}
			b' ' => out.push('+'),
			_ => out.push_str(&format!("%{:02X}", b)),
		}
	}
	out
}

/// The process-wide TODO list shared by the `todo_*` tools and the TUI panel.
///
/// Both sides resolve the same instance, so a list the user sees in the TUI is
/// the list these tools mutate. The in-memory store is enough for a session; a
/// SQLite-backed `TodoStore` can replace it once persistence is wired through
/// `crates/store`.
fn todo_api_handle() -> &'static TodoApi {
	todo_api()
}

fn todo_filter(args: &Value) -> Result<TodoFilter, String> {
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

fn resolve_todo_id(raw: &str) -> Result<todo::TodoId, String> {
	todo_api_handle()
		.resolve(raw)
		.map_err(|error| error.to_string())
}

fn todo_add(title: String) -> Result<String, String> {
	let todo = todo_api_handle()
		.add(title)
		.map_err(|error| error.to_string())?;
	Ok(format!("Added TODO {}: {}", todo.id.short(), todo.title))
}

fn todo_list(filter: TodoFilter) -> Result<String, String> {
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

fn todo_toggle(id: &str, completed: bool) -> Result<String, String> {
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

fn todo_rename(id: &str, title: &str) -> Result<String, String> {
	let id = resolve_todo_id(id)?;
	let todo = todo_api_handle()
		.rename(id, title.to_string())
		.map_err(|error| error.to_string())?;
	Ok(format!("Renamed TODO {}: {}", todo.id.short(), todo.title))
}

fn todo_remove(id: &str) -> Result<String, String> {
	let id = resolve_todo_id(id)?;
	todo_api_handle()
		.remove(id)
		.map_err(|error| error.to_string())?;
	Ok(format!("Removed TODO {}.", id.short()))
}

/// Database path for the knowledge tools (`recall`, `note_*`, `memory_*`).
///
/// Set once at startup by the binary, mirroring how the TODO list reaches the
/// tools. A process-wide handle rather than a parameter keeps `execute_tool`'s
/// signature stable and lets the tool functions stay plain functions; tests point
/// it at a temporary database.
static KNOWLEDGE_DB: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Point the knowledge tools at a database. Only the first call has an effect,
/// so a test cannot be redirected mid-run by another test in the same process.
pub fn set_knowledge_db(path: impl Into<std::path::PathBuf>) -> bool {
	KNOWLEDGE_DB.set(path.into()).is_ok()
}

/// Open the configured knowledge database. Each call opens its own connection:
/// tools run inside `spawn_blocking` and `Store` is not `Sync`, so sharing one
/// connection across threads is not an option.
fn knowledge_store() -> Result<store::Store, String> {
	let path = KNOWLEDGE_DB.get().ok_or(
		"this tool needs the harness database, but none is configured in this build",
	)?;
	store::Store::open(path).map_err(|error| format!("opening {}: {}", path.display(), error))
}

fn recall(query: &str, limit: usize) -> Result<String, String> {
	let store = knowledge_store()?;
	let hits = store.recall(query, limit).map_err(|e| e.to_string())?;
	if hits.is_empty() {
		// Distinguishing "no match" from "nothing indexed" matters: the second
		// means the search cannot be trusted yet.
		let indexed = store.message_index_count().unwrap_or(0);
		if indexed == 0 {
			return Ok(format!(
				"No messages are indexed yet (the transcript index is empty), so nothing can match '{query}'."
			));
		}
		return Ok(format!("No stored message matches '{query}' ({indexed} messages indexed)."));
	}
	let mut out = format!("{} match(es) for '{query}':\n", hits.len());
	for hit in &hits {
		out.push_str(&format!(
			"\n--- session {} ({}) | {} | seq {} | {}\n{}\n",
			short_session(&hit.session_id),
			if hit.title.is_empty() { "untitled" } else { &hit.title },
			hit.role,
			hit.seq,
			hit.created_at,
			hit.excerpt
		));
	}
	Ok(out)
}

fn short_session(id: &str) -> String {
	let digits: String = id.chars().filter(|c| c.is_ascii_hexdigit()).take(8).collect();
	if digits.is_empty() { id.to_string() } else { digits }
}

fn note_add(kind: &str, body: &str, subject: &str) -> Result<String, String> {
	let store = knowledge_store()?;
	let note = store
		.add_note(None, kind, body, subject)
		.map_err(|e| e.to_string())?;
	Ok(format!(
		"Recorded note {} [{}]. Notes are not injected later; search them with note_search.",
		short_session(&note.id),
		note.kind
	))
}

fn note_search(query: &str, limit: usize) -> Result<String, String> {
	let store = knowledge_store()?;
	let hits = store.search_notes(query, limit).map_err(|e| e.to_string())?;
	if hits.is_empty() {
		let total = store.count_notes().unwrap_or(0);
		return Ok(format!(
			"No note matches '{query}' ({total} notes stored)."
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

/// Roots for the memory tools: the project directory (`<root>/.agents/memory/`) and
/// the directory that owns global memory (`<home>/.agents/memory/`).
///
/// Set once at startup by the binary, like `KNOWLEDGE_DB`, so `execute_tool` keeps
/// its signature. Tests point it at a temp directory instead: memory is now real
/// files on disk, and a tool test must never write into the developer's repo or
/// `$HOME` (which may be read-only).
static MEMORY_ROOTS: OnceLock<(std::path::PathBuf, std::path::PathBuf)> = OnceLock::new();

/// Point the memory tools at `project` and `home`. Only the first call has an
/// effect, so one test cannot redirect another mid-run.
pub fn set_memory_roots(
	project: impl Into<std::path::PathBuf>,
	home: impl Into<std::path::PathBuf>,
) -> bool {
	MEMORY_ROOTS.set((project.into(), home.into())).is_ok()
}

/// The project directory memory entries are written under, falling back to the
/// process CWD when no roots were configured (the binary always configures them,
/// and `current_dir` is the same directory every other tool resolves against).
fn memory_project() -> String {
	match MEMORY_ROOTS.get() {
		Some((project, _)) => project.to_string_lossy().to_string(),
		None => std::env::current_dir()
			.map(|dir| dir.to_string_lossy().to_string())
			.unwrap_or_default(),
	}
}

fn memory_store() -> store::MemoryStore {
	match MEMORY_ROOTS.get() {
		Some((project, home)) => store::MemoryStore::with_home(
			project.to_string_lossy().to_string(),
			home,
		),
		None => store::MemoryStore::new(memory_project()),
	}
}

fn memory_add(scope: &str, kind: &str, body: &str, subject: &str) -> Result<String, String> {
	// Memory is files, not rows, so this needs no database. A `project` entry lands
	// next to the code it describes, in `<cwd>/.agents/memory/`, and a `global` one in
	// `~/.agents/memory/`, so the user can read and edit either with any editor.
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

fn memory_search(query: &str, limit: usize) -> Result<String, String> {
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
		// The shared handle, not `short_session`: memory ids are shown by their tail
		// (`store::short_id`), and a handle the user cannot paste into `/memory` is
		// useless. The leading digits are a UUIDv7 timestamp shared by every entry in
		// the same ~49-day window.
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

#[cfg(test)]
#[path = "../test/tools.rs"]
mod tests;