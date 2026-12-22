use super::*;

use agents;

/// The arguments of one tool call, read field by field.
///
/// Every arm used to re-derive `args.get(..).and_then(Value::as_str)` with its
/// own error text; one reader gives the whole dispatch table the same shape and
/// the same `"{tool}: missing '..' argument"` sentence.
pub(crate) struct Args<'a> {
    tool: &'a str,
    value: &'a Value,
}

impl<'a> Args<'a> {
    pub(crate) fn new(tool: &'a str, value: &'a Value) -> Self {
        Self { tool, value }
    }

    pub(crate) fn text(&self, key: &str) -> Result<&'a str, String> {
        self.value
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{}: missing '{key}' argument", self.tool))
    }

    pub(crate) fn text_or(&self, key: &str, default: &'a str) -> &'a str {
        self.value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(default)
    }

    pub(crate) fn flag(&self, key: &str) -> bool {
        self.value
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// A count that must be positive; a zero, a negative or a non-number reads
    /// as absent and takes `default`.
    pub(crate) fn count(&self, key: &str, default: usize) -> usize {
        self.positive(key).unwrap_or(default)
    }

    /// Accepts a JSON number and a numeric string, because a model that sends
    /// `"start": "500"` must not silently fall back to line 1.
    pub(crate) fn positive(&self, key: &str) -> Option<usize> {
        let value = self.value.get(key)?;
        let n = value.as_u64().or_else(|| {
            value
                .as_str()
                .and_then(|text| text.trim().parse::<u64>().ok())
        })?;
        usize::try_from(n).ok().filter(|n| *n > 0)
    }
}

/// Execute a registered tool by name with JSON arguments, returning a string result.
///
/// A tool the project's config switched off is refused here as well as removed
/// from the offered list: the list is built once per turn, so a call that
/// arrives with the name anyway — a stale transcript replayed after a config
/// change, an MCP alias resolving late — must still be refused rather than run.
pub fn execute_tool(name: &str, args: &Value) -> Result<String, String> {
    if is_tool_disabled(name) {
        return Err(format!(
            "{} is disabled by this project's .agents/config.toml (disabled_tools), so \
			 it cannot run here",
            name
        ));
    }
    let result = run_tool(name, &Args::new(name, args)).map_err(ToolOutput::clipped)?;
    Ok(clip_tool_output(result))
}

/// Dispatches one call. `execute_tool` owns the disabled check and the clipping;
/// this is the table.
fn run_tool(name: &str, args: &Args) -> Result<String, ToolOutput> {
    let result = match name {
        "read_file" => read_file(
            args.text("path")?,
            args.count("start", 1),
            args.positive("end"),
        )?,
        "read_image" => read_image(args.text("path")?)?,
        "generate_image" => generate_image(
            args.text("prompt")?,
            args.value.get("path").and_then(Value::as_str),
            args.value.get("size").and_then(Value::as_str),
            args.value.get("model").and_then(Value::as_str),
        )?,
        "read_lines" => read_file_lines(
            args.text("path")?,
            args.count("start", 1),
            args.positive("end"),
        )?,
        "str_replace" => str_replace(
            args.text("path")?,
            args.text("old_str")?,
            args.text("new_str")?,
            args.flag("replace_all"),
        )?,
        "write_file" => write_file(
            args.text("path")?,
            args.text("content")?,
            args.flag("create_new"),
        )?,
        "list_dir" => {
            let path = args.text_or("path", ".");
            let recursive = args.flag("recursive");
            let max_depth = args.count("max_depth", 8);
            let include_hidden = args.flag("include_hidden");
            let max_results = args.count("max_results", 500);
            list_dir(path, recursive, max_depth, include_hidden, max_results)?
        }
        "find_files" => {
            let pattern = args.text("pattern")?;
            let base = args.text_or("base", ".");
            let max_results = args.count("max_results", 500);
            find_files(pattern, base, max_results)?
        }
        "grep" => {
            let pattern = args.text("pattern")?;
            let path = args.text_or("path", ".");
            let glob_filter = args.value.get("glob").and_then(Value::as_str);
            let ignore_case = args.flag("ignore_case");
            let fixed_strings = args.flag("fixed_strings");
            let max_results = args.count("max_results", 100);
            grep(
                pattern,
                path,
                glob_filter,
                ignore_case,
                fixed_strings,
                max_results,
            )?
        }
        "bash" => {
            let command = args.text("command")?;
            // OpenCode-style explicit background execution. The legacy Ctrl-B and
            // long-timeout hand-off paths remain available when this is omitted.
            let workdir = args.text_or("workdir", "");
            if args.flag("background") {
                let log = args.text_or("log", "");
                let log = if log.trim().is_empty() {
                    background::managed_log_path()
                } else {
                    log.to_string()
                };
                background::start_in(command, &log, workdir)
                    .map(|id| background::started_message(&id, &log))?
            } else {
                // The model decides per call, and `command_timeout` keeps the value
                // bounded so a typo cannot stall a turn for hours.
                let timeout = sandbox::command_timeout(args.positive("timeout_secs"));
                // A call that asked for a long timeout is announcing that it expects to
                // be slow. Waiting for it is what leaves the user with no escape but
                // Ctrl-C, so past `ESCALATE_AFTER` the command becomes a job instead of
                // blocking the turn. A default call (no `timeout_secs`) is expected to
                // finish and is waited for, with Ctrl-B as the explicit way out.
                let escalate = background::escalation(args.positive("timeout_secs"));
                background::run_bash_in(
                    command,
                    std::time::Instant::now() + timeout,
                    escalate,
                    workdir,
                )
            }
        }
        "background_exec" => {
            let command = args.text("command")?;
            let log = args.text("log")?;
            background::start(command, log)
                .map(|id| background::started_message(&id, log.trim()))?
        }
        "background_poll" => background::poll(args.text_or("id", ""))?,
        "background_kill" => background::kill(args.text("id")?)?,
        "request_access" => request_access(args)?,
        // Answered by the session's turn loop, which owns the approver and the audit
        // log. Refused here as well as intercepted there: the dispatcher is public, and
        // "the caller never does that" is not a boundary.
        "request_admin" => {
            return Err(ToolOutput::err(
                "request_admin is answered by the session's turn loop, which asks the user: \
				 it cannot run through the tool dispatcher, and it never grants a privileged shell"
                    .to_string(),
            ));
        }
        "web_search" => {
            let query = args.text("query")?;
            let max_results = args.count("max_results", 5);
            web_search(query, max_results)?
        }
        "web_fetch" => {
            let url = args.text("url")?;
            let max_bytes = args.count("max_bytes", 8192);
            web_fetch(url, max_bytes)?
        }
        "todo_add" => todo_add(args.text("title")?.to_string())?,
        "todo_list" => todo_list(parse_todo_filter(args)?)?,
        "todo_toggle" => {
            let id = args.text("id")?;
            let completed = args
                .value
                .get("completed")
                .and_then(Value::as_bool)
                .ok_or_else(|| format!("todo_toggle: missing 'completed' argument"))?;
            todo_toggle(id, completed)?
        }
        "todo_rename" => {
            let id = args.text("id")?;
            let title = args.text("title")?;
            todo_rename(id, title)?
        }
        "todo_remove" => todo_remove(args.text("id")?)?,
        "decision_ask" => decision_ask(args.value)?,
        "multiple_ask" => multiple_ask(args.value)?,
        "decision_list" => decision_list(args.value)?,
        "recall" => recall(args.text("query")?, args.count("limit", 8))?,
        "mailbox_send" => mailbox_send(&args)?,
        "mailbox_recv" => mailbox_recv(&args)?,
        "spawn" => spawn(&args)?,
        "note_add" => {
            let body = args.text("body")?;
            let kind = args.text_or("kind", "fact");
            let subject = args.text_or("subject", "");
            note_add(kind, body, subject)?
        }
        "note_search" => {
            let query = args.text("query")?;
            let limit = args.count("limit", 10);
            note_search(query, limit, parse_note_scope(args)?)?
        }
        "memory_add" => {
            let body = args.text("body")?;
            let kind = args.text_or("kind", "fact");
            let scope = args.text_or("scope", "global");
            let subject = args.text_or("subject", "");
            memory_add(scope, kind, body, subject)?
        }
        "memory_search" => memory_search(args.text("query")?, args.count("limit", 10))?,
        "semantic_search" => {
            let query = args.text("query")?;
            let limit = args.count("limit", 8);
            let kind = args.value.get("kind").and_then(Value::as_str);
            semantic_search(query, limit, kind)?
        }
        "list_subagents" => list_subagents()?,
        _ => return Err(ToolOutput::err(format!("unknown tool: {}", name))),
    };
    Ok(result)
}

fn parse_todo_filter(args: &Args) -> Result<TodoFilter, ToolOutput> {
    match args.text_or("filter", "all") {
        "all" => Ok(TodoFilter::All),
        "active" => Ok(TodoFilter::Active),
        "completed" => Ok(TodoFilter::Completed),
        other => Err(ToolOutput::err(format!(
            "todo_list: unknown filter '{}' (use all, active, or completed)",
            other
        ))),
    }
}

fn parse_note_scope(args: &Args) -> Result<NoteSearchScope, ToolOutput> {
    match args.value.get("scope").and_then(Value::as_str) {
        None | Some("all") => Ok(NoteSearchScope::All),
        Some("run") => Ok(NoteSearchScope::Run),
        Some(other) => Err(ToolOutput::err(format!(
            "note_search: 'scope' must be 'all' or 'run', got '{other}'"
        ))),
    }
}

/// `request_access` asks for either a directory or the network namespace, and
/// the network check comes first: a model that asked for the network must never
/// be told its `path` is missing.
fn request_access(args: &Args) -> Result<String, ToolOutput> {
    if args.flag("network") {
        sandbox::add_access_grant(permissions::AccessGrant::network());
        return Ok(
            "network access is granted; commands run from this session can reach the network now. \
			 A one-turn approval ends with this turn, a session approval is kept on resume, and a \
			 project approval is kept for every session in this directory."
                .to_string(),
        );
    }
    let path = args.text("path").map_err(|missing| {
        ToolOutput::err(format!(
            "{missing} (pass network: true to ask for network access instead)"
        ))
    })?;
    let write = match args.text_or("access", "read") {
        "read" => false,
        "write" => true,
        other => {
            return Err(ToolOutput::err(format!(
                "request_access: 'access' must be 'read' or 'write', got '{other}'"
            )));
        }
    };
    let grant = sandbox::grant_directory(path, write).map_err(ToolOutput::err)?;
    let message = format!(
        "{} access to {} is granted; bash can use it now. A one-turn approval ends with this turn, a session approval is kept on resume, and a project approval is kept for every session in this directory.",
        grant.mode_label(),
        grant.path
    );
    sandbox::add_access_grant(grant);
    Ok(message)
}

fn list_subagents() -> Result<String, String> {
    agents::AgentStore::open()
        .and_then(|store| store.list())
        .map(|agents| render_subagent_list(&agents))
        .map_err(|e| format!("list_subagents: {e}"))
}

/// Renders the installed agents as the `list_subagents` result.
///
/// Split out so the wording — including the empty install and the `-`
/// placeholders — is testable without a filesystem: `agents::Agent` can be built
/// in memory, while `AgentStore::open()` needs `$HOME`.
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

/// The error half of one tool call: the text the model reads back.
///
/// `run_tool` returns `Result<String, ToolOutput>` so every implementation's
/// plain `Result<_, String>` converts with `?`, and `execute_tool` clips both
/// sides through [`ToolOutput::clipped`] before the model sees either.
pub(crate) struct ToolOutput(String);

impl From<String> for ToolOutput {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl ToolOutput {
    pub(crate) fn err(text: String) -> Self {
        Self(text)
    }

    /// The clipped form the model sees.
    pub(crate) fn clipped(self) -> String {
        clip_tool_output(self.0)
    }
}

/// Clips one result to the shared 40k-char envelope.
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
