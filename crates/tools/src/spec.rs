use super::*;

/// Upper bound on a single tool result the model sees. Dumping a large file or
/// database through `bash` used to fill the whole context window in one call.
pub(super) const MAX_TOOL_OUTPUT_CHARS: usize = 40_000;
pub(super) const TOOL_OUTPUT_HEAD_CHARS: usize = 32_000;
pub(super) const TOOL_OUTPUT_TAIL_CHARS: usize = 8_000;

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

