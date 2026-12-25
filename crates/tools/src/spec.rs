use std::borrow::Cow;

use super::*;

// The output envelope. A result larger than the cap is clipped head+tail, so
// each reader budget sits just below it to keep its own footer alive.
pub(super) const MAX_TOOL_OUTPUT_CHARS: usize = 40_000;
pub(super) const TOOL_OUTPUT_HEAD_CHARS: usize = 32_000;
pub(super) const TOOL_OUTPUT_TAIL_CHARS: usize = 8_000;

pub(super) const READ_MAX_CHARS: usize = 39_000;

/// One very long matching line can crowd out every other `grep` hit.
pub(super) const GREP_LINE_MAX_CHARS: usize = 400;

/// Refusing an oversized file up front matters because the whole file is loaded
/// before the output is clipped: a 500 MB log spikes RSS and can trigger the OOM
/// killer. Slice such a file with `bash` (`head`/`tail`) or search it with `grep`.
pub(super) const MAX_READ_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// A tool the dispatcher can run: name, description and JSON Schema.
///
/// `name`/`description` are `Cow` so MCP specs carry runtime-built `mcp__` aliases
/// while the built-ins borrow static strings. Only `Serialize`: the wire body embeds
/// `ToolSpec` directly, and `Cow<'static, str>` cannot deserialize without
/// `'de: 'static`.
#[derive(Debug, Clone, Serialize)]
pub struct ToolSpec {
    pub name: Cow<'static, str>,
    pub description: Cow<'static, str>,
    pub parameters: Value,
}

impl ToolSpec {
    /// From static strings, so the built-in list allocates nothing.
    pub fn new(name: &'static str, description: &'static str, parameters: Value) -> Self {
        Self {
            name: Cow::Borrowed(name),
            description: Cow::Borrowed(description),
            parameters,
        }
    }

    /// From owned strings, for MCP-sourced specs built at runtime.
    pub fn owned(name: String, description: String, parameters: Value) -> Self {
        Self {
            name: Cow::Owned(name),
            description: Cow::Owned(description),
            parameters,
        }
    }

    /// The built-in name, panicking for a spec that was not built here.
    pub(crate) fn builtin_name(&self) -> &'static str {
        match &self.name {
            Cow::Borrowed(name) => name,
            Cow::Owned(_) => unreachable!("built-in ToolSpec names are always &'static str"),
        }
    }
}

/// Tool definitions for reading, writing, searching, and executing commands. The
/// implementations enforce the sandbox restrictions configured in `sandbox`.
pub fn tools() -> &'static [ToolSpec] {
    static TOOLS: OnceLock<Vec<ToolSpec>> = OnceLock::new();
    TOOLS.get_or_init(|| {
		vec![
			ToolSpec::new(
				"read_file",
				"Read a UTF-8 text file. Returns the whole file when it fits in one tool result (about 39k characters); a larger file comes back as the first page plus a footer naming the total line count and the `start` that continues it. Pass start and end to read any line range of a long file.",
				json!({"type":"object","properties":{"path":{"type":"string","description":"Path of the file to read. A leading `~` is expanded to the home directory."},"start":{"type":"integer","description":"First line to return (1-based). Defaults to 1."},"end":{"type":"integer","description":"Last line to return (inclusive). Defaults to end of file."}},"required":["path"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"read_lines",
				"Read a range of lines from a UTF-8 text file. Line numbers are 1-based and inclusive, so this replaces `sed -n 'START,ENDp'` and `head`/`tail`. Prefer it over bash for reading a slice of a file. A result is capped at about 39k characters and its footer names the next start when it stopped early.",
				json!({"type":"object","properties":{"path":{"type":"string","description":"Path of the file to read. A leading `~` is expanded to the home directory."},"start":{"type":"integer","description":"First line to return (1-based). Defaults to 1."},"end":{"type":"integer","description":"Last line to return (inclusive). Defaults to end of file."}},"required":["path"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"read_image",
				"Look at an image file (PNG, JPEG, GIF, or WebP). The image is attached to the conversation as a message right after this result, so describe what you actually see. Images up to 8 MB; use bash to shrink a larger one. A screenshot, a diagram, or a picture a command produced all work here.",
				json!({"type":"object","properties":{"path":{"type":"string","description":"Path of the image file. A leading `~` is expanded to the home directory."}},"required":["path"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"str_replace",
				"Replace exact text in a UTF-8 file. By default old_str must occur exactly once; set replace_all to rewrite every occurrence. Prefer this over bash/sed/python for text edits. Copy old_str from a fresh read_file/read_lines result, complete lines preferred; a snippet that starts or ends inside a word or number is rejected because it would change only part of it.",
				json!({"type":"object","properties":{"path":{"type":"string","description":"Path of the file to edit. A leading `~` is expanded to the home directory."},"old_str":{"type":"string","description":"Exact text to replace; must occur exactly once unless replace_all is true."},"new_str":{"type":"string","description":"Replacement text."},"replace_all":{"type":"boolean","description":"Replace every occurrence of old_str. Defaults to false."}},"required":["path","old_str","new_str"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"write_file",
				"Write UTF-8 text to a file, creating or replacing it. Set create_new to refuse replacement.",
				json!({"type":"object","properties":{"path":{"type":"string","description":"Path of the file to write. A leading `~` is expanded to the home directory."},"content":{"type":"string","description":"Full file content."},"create_new":{"type":"boolean","description":"Only create a new file; fail if the destination already exists."}},"required":["path","content"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"list_dir",
				"List directory entries, optionally recursively. A directory outside the current read permissions asks the user to approve read-only listing access before it runs; the launch directory, `/tmp` and directories already granted are listed without asking.",
				json!({"type":"object","properties":{"path":{"type":"string","description":"Directory to list. Defaults to \".\"."},"recursive":{"type":"boolean","description":"Recurse into subdirectories. Defaults to false."},"max_depth":{"type":"integer","description":"Maximum recursion depth when recursive. Defaults to 8."},"include_hidden":{"type":"boolean","description":"Include entries whose name starts with a dot. Defaults to false."},"max_results":{"type":"integer","description":"Maximum entries to return. Defaults to 500."}},"required":[],"additionalProperties":false}),
			),
			ToolSpec::new(
				"find_files",
				"Find files and directories by glob pattern, e.g. \"**/*.rs\" or \"src/*.toml\".",
				json!({"type":"object","properties":{"pattern":{"type":"string","description":"Glob pattern relative to base. Use ** to recurse."},"base":{"type":"string","description":"Directory to search from. Defaults to \".\"."},"max_results":{"type":"integer","description":"Maximum paths to return. Defaults to 500."}},"required":["pattern"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"grep",
				"Search file contents with ripgrep (rg), falling back to grep. Returns matching lines with file and line number. Each match line is clipped to 400 characters, and max_results caps the number returned; a footer says when more matches exist.",
				json!({"type":"object","properties":{"pattern":{"type":"string","description":"Regex to search for (literal text when fixed_strings is true)."},"path":{"type":"string","description":"File or directory to search. Defaults to \".\"."},"glob":{"type":"string","description":"Only search files matching this glob, e.g. \"*.rs\"."},"ignore_case":{"type":"boolean","description":"Case-insensitive search. Defaults to false."},"fixed_strings":{"type":"boolean","description":"Treat pattern as literal text instead of a regex. Defaults to false."},"max_results":{"type":"integer","description":"Maximum matching lines to return. Defaults to 100."}},"required":["pattern"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"bash",
				"Use for foreground builds, tests, git and pipelines when the next step needs their result. Set `query` to return only output lines containing a case-insensitive substring (foreground calls only); this is useful for filtering build output without a shell search program. Set `background: true` to start a managed background job that returns immediately; completion and output are available via background_poll. Prefer background for long jobs that can overlap other work. Run in the launch working directory. Each call starts a fresh shell, so a `cd` does not persist to the next bash call and the file tools never see it; change directory inside the same command (`cd sub && cargo test`) instead of relying on state. Use the dedicated file tools for reading and editing. Write access is limited to the launch directory and /tmp; ask the user to grant write access before using another directory. Commands are killed after 5 minutes by default; pass timeout_secs (1-3600) for a long test run, and the timeout applies only to this call. Put a long command's progress somewhere durable (`cmd 2>&1 | tee /tmp/x.log`) because on a timeout only the last 2000 chars of stderr are reported. stdin is closed. A process started here does not survive the call, so for a job of unknown duration use background: true instead. If a command backgrounds work anyway, redirect both streams (`cmd >/tmp/log 2>&1 &`) so the result is not delayed by the open pipe.",
				json!({"type":"object","properties":{"command":{"type":"string","description":"Command line passed to bash -c."},"query":{"type":"string","description":"Optional case-insensitive substring filter for completed foreground output."},"timeout_secs":{"type":"integer","description":"Seconds this command may run before it is killed. Defaults to 300; clamped to 1..=3600."},"background":{"type":"boolean","description":"Start without waiting and return a job id; completion is available via background_poll."},"workdir":{"type":"string","description":"Working directory for this command, relative to the launch directory or absolute."},"log":{"type":"string","description":"Optional full-output log path for background execution; defaults to a managed temporary log."}},"required":["command"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"background_exec",
				"Prefer for long or unpredictable jobs (full test sweeps, bulk copies) while independent work continues. Redirect output to the .log/.txt path in `log` (e.g. `cmd >> /tmp/job.log 2>&1`); only the last 2000 chars per stream are reported. Check the job ID with background_poll before reporting completion; avoid busy polling. Same sandbox as bash, persistent grants only, no one-turn approvals. Jobs stop on harness exit or after 45 minutes. If the limit is reached, give the user the command and log path.",
				json!({"type":"object","properties":{"command":{"type":"string","description":"Command line passed to bash -c. Redirect its output into the log path."},"log":{"type":"string","description":"Where the command writes its output; must end in .log or .txt, e.g. /tmp/copy.log"}},"required":["command","log"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"background_poll",
				"Check a background job. Pass its id to get state (running / exited N / killed), elapsed time, the log path, and the output written since the last poll; omit the id to list this session's jobs. For a running job with no new output, wait for the interval suggested in the result before polling again; do not poll in a tight loop. Read the log file with read_file when you need the full output.",
				json!({"type":"object","properties":{"id":{"type":"string","description":"Job id from background_exec. Omit to list every job in this session."}},"required":[],"additionalProperties":false}),
			),
			ToolSpec::new(
				"background_kill",
				"Stop a background job by id, killing its whole process group, and report the output it had produced. Use it when the job is no longer wanted or cannot finish inside the 45 minute limit.",
				json!({"type":"object","properties":{"id":{"type":"string","description":"Job id from background_exec."}},"required":["id"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"request_admin",
				"Request one system administration operation you cannot do yourself, for example installing a missing development package that a build needs. This does NOT give you a privileged shell: there is no field for a command line, a script, a shell or a password. In the default 'manual' mode the user is shown the request, performs it themselves, and you get back whether they report it done. In 'os-managed' mode the harness runs the exact operation with `sudo -n` and the user's sudoers policy decides. In 'privileged' mode you may instead name a bare program in `command` and its separate words in `args`; the harness shows the user that exact `sudo -n` command line, and runs it only if they approve that one request — so it never becomes a way to run a second command, and a program the user did not list is refused. The result carries verified=true only when the host's command actually exited successfully. Use it after a command failed for a missing dependency, then retry the command to check. It is unavailable in a sub-agent, a scheduled job and a non-interactive run, and it must be enabled by the user in ~/.agents/config.toml; when it is refused, say what the user should install or restart.",
				json!({"type":"object","properties":{"operation":{"type":"string","enum":["install_package","restart_service"],"description":"The kind of operation to ask for. Omit it when you name a command in privileged mode."},"target":{"type":"string","description":"The bare package or service name, for example libssl-dev or postgresql. No command, no arguments, no path. Omit it when you name a command in privileged mode."},"command":{"type":"string","description":"Privileged mode only: one bare program name from the user's list, for example apt-get or systemctl. No path, no arguments, no shell operators."},"args":{"type":"array","items":{"type":"string"},"description":"Privileged mode only: one entry per argument, for example [\"install\",\"-y\",\"libssl-dev\"]. Each entry is passed as one argument to the program, so a space or a ';' inside an entry is literal."},"reason":{"type":"string","description":"One sentence saying why the operation is needed, in terms of the work you are doing."}},"required":["reason"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"web_search",
				"Search the web with DuckDuckGo and return a list of results.",
				json!({"type":"object","properties":{"query":{"type":"string","description":"Search query."},"max_results":{"type":"integer","description":"Maximum results to return. Defaults to 5."}},"required":["query"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"web_fetch",
				"Fetch a URL and return its text content.",
				json!({"type":"object","properties":{"url":{"type":"string","description":"URL to fetch."},"max_bytes":{"type":"integer","description":"Maximum bytes of body to return. Defaults to 8192."}},"required":["url"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"generate_image",
				"Create an image from a text prompt with the configured image provider and save it to a file. Returns the path; call read_image on that path to check the result. Needs an `[image]` section in .agents/config.toml, so it may be unavailable here.",
				json!({"type":"object","properties":{"prompt":{"type":"string","description":"What the image should show. Be concrete about subject, style, and composition."},"path":{"type":"string","description":"Where to save it. Defaults to a generated/<slug>-<time>.png under the launch directory."},"size":{"type":"string","description":"Image size as WIDTHxHEIGHT, for example 1024x1024. Defaults to the configured size."},"model":{"type":"string","description":"Image model to use. Defaults to the configured model."}},"required":["prompt"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"todo_add",
				"Add an item to this session's TODO list when planning multi-step work. Returns the new item's id.",
				json!({"type":"object","properties":{"title":{"type":"string","description":"What needs to be done."}},"required":["title"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"todo_list",
				"List this session's TODO items newest first, with ids, completion state, and counts. Use it to review the current plan. Each session (including a sub-agent) owns its own list.",
				json!({"type":"object","properties":{"filter":{"type":"string","enum":["all","active","completed"],"description":"Which items to list. Defaults to all."}},"additionalProperties":false}),
			),
			ToolSpec::new(
				"todo_toggle",
				"Mark one of this session's TODO items completed or active. Accepts a full id or a unique id prefix.",
				json!({"type":"object","properties":{"id":{"type":"string","description":"TODO id or unique prefix."},"completed":{"type":"boolean","description":"true marks it completed, false marks it active."}},"required":["id","completed"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"todo_rename",
				"Rename one of this session's TODO items. Accepts a full id or a unique id prefix.",
				json!({"type":"object","properties":{"id":{"type":"string","description":"TODO id or unique prefix."},"title":{"type":"string","description":"New title."}},"required":["id","title"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"todo_remove",
				"Remove one of this session's TODO items. Accepts a full id or a unique id prefix.",
				json!({"type":"object","properties":{"id":{"type":"string","description":"TODO id or unique prefix."}},"required":["id"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"recall",
				"Search every past session's transcript in this harness database. Use it when the user refers to earlier work you cannot see (\"like we did before\", \"the bug we fixed\"), or before re-deriving something from scratch. Returns the matching message, its session id, role, and an excerpt; `--resume <session id>` reopens a session it names.",
				json!({"type":"object","properties":{"query":{"type":"string","description":"Words to look for. Terms are matched literally and all must appear."},"limit":{"type":"integer","description":"Maximum messages to return. Defaults to 8."}},"required":["query"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"note_add",
				"Record a durable fact worth keeping after this session: a non-obvious build step, a gotcha, or a decision with its reason. Notes are cheap and uncurated, and are NOT shown in later sessions automatically (only via note_search). During a delegation the note is tagged with the run, so the leader and sibling sub-agents can find it with note_search scope 'run'. Keep the durable fact, not a transcript.",
				json!({"type":"object","properties":{"body":{"type":"string","description":"The fact, in one or two sentences."},"kind":{"type":"string","description":"Free-form label, e.g. fact, gotcha, decision, todo. Defaults to fact."},"subject":{"type":"string","description":"What the note is about: file paths or symbols, so staleness can be re-checked."}},"required":["body"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"note_search",
				"Search notes recorded in earlier sessions. Search here before concluding that something is undocumented. Inside a delegation, pass scope 'run' to read what the leader and the other sub-agents in this run have already recorded.",
				json!({"type":"object","properties":{"query":{"type":"string","description":"Words to look for; matched literally."},"limit":{"type":"integer","description":"Maximum notes to return. Defaults to 10."},"scope":{"type":"string","enum":["all","run"],"description":"'all' (default) searches every note; 'run' searches notes tagged with this delegation run plus untagged notes."}},"required":["query"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"memory_add",
				"Promote a fact into curated memory, which IS injected into the system prompt of every later session. Use sparingly: it costs context permanently, so prefer note_add unless the fact is reviewed, stable, and broadly useful. Writes a Markdown file with YAML front matter under `<cwd>/.agents/memory/` (scope 'project') or `~/.agents/memory/` (scope 'global'), so the user can read and edit it directly; use scope 'project' for facts only true in this working directory. Machine-wide entries read from `/etc/my-harness/memory/` are shown in the prompt too, but they are administrator-installed and read-only; there is no writable 'system' scope.",
				json!({"type":"object","properties":{"body":{"type":"string","description":"The fact, in one or two sentences."},"kind":{"type":"string","description":"Free-form label. Defaults to fact."},"scope":{"type":"string","enum":["global","project"],"description":"'global' everywhere, 'project' only in this directory. Defaults to global. The machine-wide 'system' scope is read-only and not accepted here."},"subject":{"type":"string","description":"What the memory is about: file paths or symbols, so staleness can be re-checked."}},"required":["body"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"memory_search",
				"Look up established decisions and constraints in curated memory. Search full entries when a summary lacks detail or was omitted from the prompt.",
				json!({"type":"object","properties":{"query":{"type":"string","description":"Words to look for; matched literally."},"limit":{"type":"integer","description":"Maximum notes to return. Defaults to 10."}},"required":["query"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"semantic_search",
				"When recall or another literal search misses or wording differs, describe the concept to search indexed knowledge by meaning. Choose kind 'note' for discoveries, 'memory' for curated facts, or 'message' (default) for conversations. Not a source-code or run-scoped search. Requires [embedding] and a populated index; compare scores only within one result.",
				json!({"type":"object","properties":{"query":{"type":"string","description":"What you are looking for, in your own words. Not keywords — a full sentence works better here than it does in the FTS tools."},"kind":{"type":"string","enum":["message","note","memory"],"description":"Which corpus: 'message' (the transcript, default), 'note' (notes), or 'memory' (curated memory files)."},"limit":{"type":"integer","description":"Maximum hits to return. Defaults to 8."}},"required":["query"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"subagent",
				"Delegate one self-contained task to a sub-agent and get its report back. The sub-agent runs its own session with its own tool loop (so it can read, edit, and run commands itself) and returns only its final answer, keeping its exploration out of this conversation's context. Use it when the task means reading many files or producing a focused summary; do the work yourself when it is a single edit. Every sub-agent edit or command is checked against the rules of the agent it runs as, and a rule this session denies stays denied. `agent` is required and must name an installed agent. Use `list_subagents` to see available names. `scope` keeps lanes apart: 'repo' for code exploration, review, and edits (no web), 'web' for external research (no local files or shell), 'all' when a task genuinely needs both. Every child keeps the knowledge tools (`recall`, `note_*`, `memory_*`) and `todo_*`; notes are tagged with this delegation run, so the leader and sibling sub-agents can share findings with `note_search` scope 'run'. Sub-agents cannot delegate further, and this call waits for the report.",
				json!({"type":"object","properties":{"task":{"type":"string","description":"The whole task as a self-contained prompt: what to find, change, or report, and what the answer should look like. The sub-agent sees none of this conversation."},"agent":{"type":"string","description":"Installed agent to run as, e.g. 'explorer'. Its system prompt is the sub-agent's instructions and its permission rules bound what it may do."},"scope":{"type":"string","enum":["all","repo","web"],"description":"Lane the child may work in. 'repo' keeps local file and shell tools and drops web; 'web' keeps web_fetch/web_search and drops local file and shell tools; 'all' (default) keeps everything. Knowledge and TODO tools are always kept."},"effort":{"type":"string","enum":["none","minimal","low","medium","high","xhigh","max","default","off"],"description":"Reasoning effort. Inherits the parent setting if omitted; use default for a model without effort support."},"model":{"type":"string","description":"Optional model override, so cheap exploration can go to a smaller model. Defaults to the agent's preferred model, then this session's model."},"provider":{"type":"string","description":"Optional saved provider to run the sub-agent on. Defaults to the agent's preferred provider, then this session's provider."},"background":{"type":"boolean","description":"When offered, true starts the delegation as a background job (requires scope 'repo') and returns a receipt instead of waiting. Must be true or false; omit for the ordinary synchronous call."}},"required":["task","agent"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"mailbox_send",
				"Post a message into this swarm run's mailbox. A worker reports findings this way: the orchestrator reads them between tasks, so a report reaches the run even when the worker's final answer is short. Address the orchestrator (the default) or another worker by role name — a peer will only see it if it is told to read its mailbox, which v1 workers never are, so treat `to` as a note-to-file for the leader. `kind` says what it is: 'report' (default for a finding), 'status', 'question', 'checkpoint' or 'note'. Use `note_add` instead when the next task should find it by search: notes are the shared bus, the mailbox is the run's log.",
				json!({"type":"object","properties":{"body":{"type":"string","description":"The message. A report should stand alone: what you found, where, and what it means."},"subject":{"type":"string","description":"One line naming the message, shown before the body."},"kind":{"type":"string","enum":["report","status","question","checkpoint","note"],"description":"What kind of message this is. Defaults to report."},"to":{"type":"string","description":"Recipient: 'orchestrator' (default) or a worker's role name."}},"required":["body"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"mailbox_recv",
				"Read the messages waiting in this run's mailbox, oldest first, and advance your read position past them. Each call returns only what arrived since the last one, so a message you have seen is not shown again. Use it after spawning tasks to collect worker reports and to see which tasks have reported. Workers do not have this tool.",
				json!({"type":"object","properties":{"limit":{"type":"integer","description":"Maximum messages to return. Defaults to 20, capped at 50."}},"additionalProperties":false}),
			),
			ToolSpec::new(
				"spawn",
				"Ask this swarm run for a worker that runs one role's tasks. It only records the request: the run's scheduler creates the worker's session and starts its tasks, so a `spawn` call never assigns work or changes a task's status. Calling it twice for one role returns the same worker. A worker takes at most one task at a time, so two parallel tasks for a role need two roles. Workers report with `mailbox_send`; read their reports with `mailbox_recv`.",
				json!({"type":"object","properties":{"role":{"type":"string","description":"The role this worker runs, 1-32 characters (letters, digits, '-', '_'), e.g. 'builder' or 'docs-writer'. Tasks whose `role` matches go to this worker."},"agent":{"type":"string","description":"Optional installed agent whose persona and rules bound the worker."},"provider":{"type":"string","description":"Optional saved provider for this worker. Defaults to the orchestrator's provider."},"model":{"type":"string","description":"Optional model id. Defaults to the orchestrator's model."}},"required":["role"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"decision_ask",
				"Ask the user to choose between options mid-turn and wait for the answer. Use it for a genuine fork where the user's preference decides — not for questions you can answer yourself. `options` needs 2 to 8 non-empty strings, `question` names the fork, and `context` is optional extra detail. Interactive prompts wait without a time limit. In a non-interactive run (`--prompt`, a schedule, a sub-agent) no human is waiting, so it returns a fail-open line telling you to pick the most reasonable option yourself and continue.",
				json!({"type":"object","properties":{"question":{"type":"string","description":"The question the user should answer, naming the fork."},"options":{"type":"array","items":{"type":"string"},"description":"2 to 8 options to choose between, numbered 1-N."},"context":{"type":"string","description":"Optional extra detail the user should know before choosing."}},"required":["question","options"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"multiple_ask",
				"Ask the user to tick any number of options mid-turn and wait for the answer. Like `decision_ask` but the user may choose several: Space toggles a checkbox, Up/Down moves, Enter submits the ticked set, and at least one must be ticked. Typing an answer instead is exclusive — typing clears the ticks, and Enter then submits either the ticks or the text, never both. Use it for checklists (\"which of these should I include?\"), not for a fork with one right answer. `options` needs 2 to 8 non-empty strings; `timeout_secs` overrides the 300 s default (clamped to 1..=3600). Returns the chosen options as a quoted list. In a non-interactive run (`--prompt`, a schedule, a sub-agent) it returns a fail-open line telling you to pick the most reasonable options yourself and continue.",
				json!({"type":"object","properties":{"question":{"type":"string","description":"The question the user should answer, naming what to tick."},"options":{"type":"array","items":{"type":"string"},"description":"2 to 8 options that can be ticked, numbered 1-N."},"context":{"type":"string","description":"Optional extra detail the user should know before choosing."},"timeout_secs":{"type":"integer","description":"Seconds to wait for an answer. Defaults to 300, clamped to 1..=3600."}},"required":["question","options"],"additionalProperties":false}),
			),
			ToolSpec::new(
				"decision_list",
				"List this session's decisions with short ids, the chosen option when answered, and a totals line. Use `filter` to show pending, answered, or all decisions.",
				json!({"type":"object","properties":{"filter":{"type":"string","enum":["pending","answered","all"],"description":"Which decisions to list. Defaults to pending."}},"additionalProperties":false}),
			),
			ToolSpec::new(
				"list_subagents",
				"List the installed sub-agents this session can delegate to with the `subagent` tool's `agent` argument (the same set the `@<name>` mention offers). Returns each agent's name, description, preferred model and provider; use it before delegating when you do not know which personas exist. An empty install returns \"No sub-agents installed.\".",
				json!({"type":"object","properties":{},"additionalProperties":false}),
			),
		]
	})
}

/// The tools a sub-agent run never gets, and why each is gone.
///
/// `subagent` so delegation cannot recurse (`chat::MAX_SUBAGENT_DEPTH == 1` is the
/// second lock); `decision_ask` and `multiple_ask` because nobody is watching this
/// run to answer them; `request_admin` because a delegated child must not be able to
/// ask a human for root operations; `list_subagents` because a child runs a fixed
/// persona; the `background_*` family because a job the child left running would
/// outlive its turn and hold the leader's grants.
pub const SUBAGENT_EXCLUDED_TOOLS: &[&str] = &[
    "subagent",
    "request_admin",
    "decision_ask",
    "multiple_ask",
    "list_subagents",
    "background_exec",
    "background_poll",
    "background_kill",
];

/// Tools a **swarm worker** never gets, laid over [`subagent_tools`].
///
/// A worker is one attempt of one task: handed its task as the prompt, it runs and
/// returns. It keeps `mailbox_send` and loses `mailbox_recv` (a worker that could
/// read would read its peers' mail), `spawn` (a run has one orchestrator), and the
/// family [`SUBAGENT_EXCLUDED_TOOLS`] already removes.
pub const WORKER_EXCLUDED_TOOLS: &[&str] = &["mailbox_recv", "spawn", "swarm_propose_plan"];

/// The tool set a worker attempt may use: the same spec list as `subagent_tools`, so
/// a new tool is inherited (and `disabled_tools` still applies) without a second
/// registration.
pub fn worker_tools(available: &[&str]) -> Vec<&'static str> {
    subagent_tools(available)
        .into_iter()
        .filter(|name| !WORKER_EXCLUDED_TOOLS.contains(name))
        .collect()
}

/// The tool set a sub-agent run may use: the built-in list minus
/// [`SUBAGENT_EXCLUDED_TOOLS`], the project's disabled tools, and anything the parent
/// did not have.
pub fn subagent_tools(available: &[&str]) -> Vec<&'static str> {
    subagent_tools_with(available, disabled_tools())
}

/// [`subagent_tools`] against an explicit disable list, so the filter is testable
/// without mutating the process-wide set (a test that disabled `bash` would break
/// every unrelated `execute_tool("bash", …)` call).
pub fn subagent_tools_with(available: &[&str], disabled: &[String]) -> Vec<&'static str> {
    tools()
        .iter()
        .map(ToolSpec::builtin_name)
        // A child's list comes from the static spec list, not the parent's, so
        // filtering only in `run_turn` would hand it a switched-off tool.
        .filter(|name| !SUBAGENT_EXCLUDED_TOOLS.contains(name))
        .filter(|name| !disabled.iter().any(|off| off == name))
        .filter(|name| available.contains(name))
        .collect()
}

/// The read-only tool allowlist a background sub-agent may use in v1.
///
/// Background workers run without a human watching, so they get only repository
/// inspection and knowledge tools plus the background status controls the parent
/// needs to poll and stop a job. Every write, edit and shell tool is excluded even
/// when the parent has it; the background path intersects the parent's filtered
/// tool list with this set.
pub const BACKGROUND_SUBAGENT_TOOLS: &[&str] = &[
    "read_file",
    "read_lines",
    "read_image",
    "list_dir",
    "find_files",
    "grep",
    "recall",
    "note_add",
    "note_search",
    "memory_add",
    "memory_search",
    "semantic_search",
    "background_poll",
    "background_kill",
];

/// The tool set a background sub-agent may use: the parent's available tools
/// intersected with [`BACKGROUND_SUBAGENT_TOOLS`], minus disabled tools.
pub fn background_subagent_tools(available: &[&str]) -> Vec<&'static str> {
    background_subagent_tools_with(available, disabled_tools())
}

/// [`background_subagent_tools`] against an explicit disable list, for tests.
pub fn background_subagent_tools_with(
    available: &[&str],
    disabled: &[String],
) -> Vec<&'static str> {
    tools()
        .iter()
        .map(ToolSpec::builtin_name)
        .filter(|name| BACKGROUND_SUBAGENT_TOOLS.contains(name))
        .filter(|name| !disabled.iter().any(|off| off == name))
        .filter(|name| available.contains(name))
        .collect()
}

/// Which lane a sub-agent may work in.
///
/// The *tool-list* half of a lane; the agent's permission rules still bound what a
/// kept tool may touch. It exists so a leader can ask for a web researcher without
/// also handing it the repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubagentScope {
    #[default]
    All,
    Repo,
    Web,
}

impl SubagentScope {
    /// Tools that reach the network.
    const WEB: &'static [&'static str] = &["web_fetch", "web_search", "generate_image"];

    /// Tools that read, edit or run against the repository. `background_*` belongs
    /// here rather than in [`Self::WEB`]: a model that could poll a job *and* fetch
    /// a URL could move its output off the machine.
    const LOCAL: &'static [&'static str] = &[
        "read_file",
        "read_lines",
        "read_image",
        "str_replace",
        "write_file",
        "list_dir",
        "find_files",
        "grep",
        "bash",
        "background_exec",
        "background_poll",
        "background_kill",
    ];

    /// Coordination tools every sub-agent keeps regardless of lane.
    const SHARED: &'static [&'static str] = &[
        "recall",
        "note_add",
        "note_search",
        "memory_add",
        "memory_search",
        "semantic_search",
        "todo_add",
        "todo_list",
        "todo_toggle",
        "todo_rename",
        "todo_remove",
        "decision_list",
    ];

    /// Parses the tool argument. `None` for an unrecognised value so the model
    /// gets a correctable error instead of a silent fallback to `all`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "all" | "mixed" | "both" => Some(Self::All),
            "repo" | "local" | "files" | "filesystem" | "code" => Some(Self::Repo),
            "web" | "external" | "network" | "research" => Some(Self::Web),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Repo => "repo",
            Self::Web => "web",
        }
    }

    /// One sentence for the child's prompt.
    pub fn description(self) -> &'static str {
        match self {
            Self::All => "all lanes (local files, shell, and the web)",
            Self::Repo => "the repository lane (local files and shell, no web access)",
            Self::Web => "the web lane (web_fetch/web_search, no local files or shell)",
        }
    }

    /// Whether this lane keeps `name`.
    pub(crate) fn keeps(self, name: &&'static str) -> bool {
        match self {
            Self::All => true,
            Self::Repo => !Self::WEB.contains(name),
            Self::Web => !Self::LOCAL.contains(name) || Self::SHARED.contains(name),
        }
    }

    /// [`subagent_tools`] minus the tools of a lane the leader did not ask for.
    pub fn filter(self, available: &[&str]) -> Vec<&'static str> {
        subagent_tools(available)
            .into_iter()
            .filter(|name| self.keeps(name))
            .collect()
    }
}

pub fn subagent_tools_scoped(available: &[&str], scope: SubagentScope) -> Vec<&'static str> {
    scope.filter(available)
}
