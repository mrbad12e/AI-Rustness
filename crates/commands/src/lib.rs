//! Slash commands available inside the chat REPL, plus the human-readable
//! transcript summary shared with `--resume`.

mod workflow;
pub use workflow::{
    Workflow, WorkflowCommand, WorkflowDraft, WorkflowInfo, WorkflowInvocation, WorkflowReport,
    WorkflowStep, WorkflowStore, draft_from_history, render_workflow,
};

use std::fs;
use std::path::PathBuf;

use agents::AgentStore;
use anyhow::{Context, Result};
use chat_protocol::{ChatMessage, Dialect, SessionOptions};
use store::{Session, Store};

const HISTORY_LIMIT: usize = 20;
const HISTORY_TEXT_LIMIT: usize = 400;

/// One row in `/help` and the TUI command picker. `arguments` is the inline
/// usage hint (for example `[on|off]`) and is empty for zero-argument commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSpec {
    pub name: &'static str,
    pub arguments: &'static str,
    pub description: &'static str,
}

/// Single source of truth for command names, usage hints, help text, and the
/// TUI picker.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "/decide",
        arguments: "<n>",
        description: "answer the pending decision by its number (see decision_list)",
    },
    CommandSpec {
        name: "/compact",
        arguments: "",
        description: "summarize older messages to free context",
    },
    CommandSpec {
        name: "/memory",
        arguments: "[list|edit <id> [text]|remove <id>|path]",
        description: "show, edit, or prune the curated memory files injected into every session",
    },
    CommandSpec {
        name: "/dream",
        arguments: "",
        description: "curate old notes into memory (one model request)",
    },
    CommandSpec {
        name: "/memorize",
        arguments: "<task>",
        description: "consolidate and prune memory against this session's work (one model request)",
    },
    CommandSpec {
        name: "/clear",
        arguments: "",
        description: "write HANDOFF.md for the next session, then start fresh",
    },
    CommandSpec {
        name: "/rewind",
        arguments: "",
        description: "jump back to an earlier turn in the TUI",
    },
    CommandSpec {
        name: "/stream",
        arguments: "[on|off]",
        description: "toggle response streaming",
    },
    CommandSpec {
        name: "/thinking",
        arguments: "[on|off]",
        description: "turn reasoning on or off",
    },
    CommandSpec {
        name: "/effort",
        arguments: "[none|minimal|low|medium|high|xhigh|max|default]",
        description: "set reasoning effort level",
    },
    CommandSpec {
        name: "/history",
        arguments: "",
        description: "show recent turns",
    },
    CommandSpec {
        name: "/sessions",
        arguments: "",
        description: "switch sessions in the TUI",
    },
    CommandSpec {
        name: "/init",
        arguments: "",
        description: "explore the repository and create AGENTS.md",
    },
    CommandSpec {
        name: "/doctor",
        arguments: "",
        description: "check the sandbox, providers, database, MCP manifests, and model reachability",
    },
    CommandSpec {
        name: "/embed",
        arguments: "[notes|memory|transcript|all] [--rebuild]",
        description: "index the semantic search layer (needs [embedding] in .agents/config.toml)",
    },
    CommandSpec {
        name: "/export",
        arguments: "[json|markdown] [<path>]",
        description: "save this transcript to a file (JSON is lossless, Markdown is readable)",
    },
    CommandSpec {
        name: "/import",
        arguments: "<path>",
        description: "start a new session from an exported transcript",
    },
    CommandSpec {
        name: "/review",
        arguments: "[path]",
        description: "review code in the given path (or the current directory)",
    },
    CommandSpec {
        name: "/loop",
        arguments: "[<iterations>] <task>",
        description: "work autonomously until the task reports done or the cap is reached",
    },
    CommandSpec {
        name: "/skill",
        arguments: "<skill-name> [<task>|show|edit|remove]",
        description: "add, run, or manage project/global skills; /skill add asks where to store it",
    },
    CommandSpec {
        name: "/workflow",
        arguments: "<name> [<task>|show|edit|remove]",
        description: "save a reviewed command recipe from this conversation and replay it",
    },
    CommandSpec {
        name: "/agents",
        arguments: "[<name>|add|remove|show|edit]",
        description: "manage and switch assistant agents",
    },
    CommandSpec {
        name: "/mcp",
        arguments: "<search|inspect|add|list|remove> <name>",
        description: "discover and install MCP servers from the Official MCP Registry",
    },
    CommandSpec {
        name: "/schedule",
        arguments: "[list|add <name> [mode=.. every=.. task=\"..\" rules=<path>]|remove|enable|disable|run|log <name>]",
        description: "list, create, run, or inspect scheduled jobs (added by --schedule-add)",
    },
    CommandSpec {
        name: "/cost",
        arguments: "[total|prices]",
        description: "show tokens spent this session (or in the database) and their estimated cost",
    },
    CommandSpec {
        name: "/admin",
        arguments: "[status|history]",
        description: "show whether administrative requests are enabled, and their audit trail",
    },
    CommandSpec {
        name: "/new",
        arguments: "",
        description: "start a fresh conversation session",
    },
    CommandSpec {
        name: "/help",
        arguments: "",
        description: "list commands",
    },
    CommandSpec {
        name: "/quit",
        arguments: "",
        description: "exit the chat",
    },
    CommandSpec {
        name: "/provider",
        arguments: "",
        description: "switch provider and choose a model",
    },
    CommandSpec {
        name: "/models",
        arguments: "",
        description: "list models from the current provider",
    },
];

/// One word the palette offers after a command name, with the usage hint for
/// whatever follows it.
///
/// Commands whose argument is a fixed set of verbs are unusable from memory
/// (nobody remembers whether `/mcp` takes `find` or `search`), so the palette
/// completes the verbs instead of only the command name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubcommandSpec {
    pub name: &'static str,
    /// Inline usage hint for this subcommand, e.g. `<name>`; empty when none.
    pub arguments: &'static str,
    pub description: &'static str,
}

/// The `/mcp` verbs, in the order the command's own usage message names them.
pub const MCP_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec {
        name: "search",
        arguments: "<term>",
        description: "find servers in the Official MCP Registry",
    },
    SubcommandSpec {
        name: "inspect",
        arguments: "<name>",
        description: "show a server's packages, env vars, and whether it can run here",
    },
    SubcommandSpec {
        name: "add",
        arguments: "<name> [--global]",
        description: "install a server into .agents/mcp (or --global for ~/.agents/mcp), then health-check it",
    },
    SubcommandSpec {
        name: "list",
        arguments: "",
        description: "show the servers configured in both trees",
    },
    SubcommandSpec {
        name: "remove",
        arguments: "<name>",
        description: "delete a server's manifest",
    },
];

/// The `/workflow` verbs. `invoke` is the one that runs a turn; the rest
/// inspect or maintain the stored recipes.
pub const WORKFLOW_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec {
        name: "list",
        arguments: "",
        description: "show every saved recipe and its description",
    },
    SubcommandSpec {
        name: "add",
        arguments: "<name>",
        description: "draft a recipe from this conversation's bash calls, review it, then save",
    },
    SubcommandSpec {
        name: "show",
        arguments: "<name>",
        description: "print a recipe's exact saved steps",
    },
    SubcommandSpec {
        name: "edit",
        arguments: "<name>",
        description: "open the recipe's TOML in $EDITOR, then re-validate it",
    },
    SubcommandSpec {
        name: "remove",
        arguments: "<name>",
        description: "delete a saved recipe after a confirmation",
    },
    SubcommandSpec {
        name: "invoke",
        arguments: "<name> [<task>]",
        description: "run a recipe as reviewed context for one ordinary turn",
    },
];

/// The `/schedule` verbs, in the order the command's own usage message names them.
///
/// The argument form is `key=value` rather than bare positionals because a job has
/// four optional settings and only one of them (`task`) is free text: `every=30`
/// cannot be mistaken for a task, while `add nightly 30` can.
pub const SCHEDULE_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec {
        name: "list",
        arguments: "",
        description: "show every job, its next run, and its last three runs",
    },
    SubcommandSpec {
        name: "add",
        arguments: "<name> [mode=propose|apply] [every=<minutes>] [task=\"...\"] [rules=<path>]",
        description: "create a job (defaults: the dream pass, propose-only, daily)",
    },
    SubcommandSpec {
        name: "remove",
        arguments: "<name>",
        description: "delete a job and its run history",
    },
    SubcommandSpec {
        name: "enable",
        arguments: "<name>",
        description: "allow a job to run again",
    },
    SubcommandSpec {
        name: "disable",
        arguments: "<name>",
        description: "stop a job from being due; its history is kept",
    },
    SubcommandSpec {
        name: "run",
        arguments: "<name>",
        description: "run a job now, whether or not it is due (needs the model)",
    },
    SubcommandSpec {
        name: "log",
        arguments: "<name> [<runs>]",
        description: "show every recorded run with its full summary or proposal",
    },
];

/// The `/cost` verbs. Three, because they answer three different questions: what
/// did this conversation cost, what has this database cost, and what rates is the
/// arithmetic using.
pub const COST_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec {
        name: "total",
        arguments: "",
        description: "every request recorded in this database, not just this session",
    },
    SubcommandSpec {
        name: "prices",
        arguments: "",
        description: "the price table in effect and which config files supplied it",
    },
];

/// The subcommands the input palette offers after `command`.
///
/// A command without a fixed verb set returns an empty slice, so the palette
/// keeps its existing name-only behaviour.
pub fn subcommands(command: &str) -> &'static [SubcommandSpec] {
    match command {
        "/mcp" => MCP_SUBCOMMANDS,
        "/schedule" => SCHEDULE_SUBCOMMANDS,
        "/cost" => COST_SUBCOMMANDS,
        "/workflow" => WORKFLOW_SUBCOMMANDS,
        _ => &[],
    }
}

/// How many turns `/loop` runs when the user does not name a cap.
pub const DEFAULT_LOOP_ITERATIONS: usize = 5;

/// Hard ceiling for `/loop`, so a typo cannot start an unattended run that
/// keeps issuing model requests for hours.
pub const MAX_LOOP_ITERATIONS: usize = 20;

/// The line a model ends its final message with when a `/loop` task is done.
///
/// This is a text protocol rather than a tool because `/loop` adds no tool to
/// the model's palette: a normal turn already answers, and the loop only needs
/// a way to tell "finished" from "stopped early".
pub const LOOP_DONE: &str = "LOOP_DONE";

pub fn help_text() -> String {
    let usages: Vec<String> = COMMANDS
        .iter()
        .map(|spec| {
            if spec.arguments.is_empty() {
                spec.name.to_string()
            } else {
                format!("{} {}", spec.name, spec.arguments)
            }
        })
        .collect();
    let width = usages.iter().map(String::len).max().unwrap_or(0);
    let rows: Vec<String> = COMMANDS
        .iter()
        .zip(usages)
        .map(|(spec, usage)| format!("  {usage:<width$}  {}", spec.description))
        .collect();
    format!("Commands:\n{}", rows.join("\n"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToggleArg {
    Toggle,
    On,
    Off,
    Invalid(String),
}

/// A subcommand of `/agents`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentSubcommand {
    List,
    Activate(String),
    Add(String),
    Remove(String),
    Show(String),
    Edit(String),
    Unknown(String),
}

/// What `/memory` should do. Parsed here so the REPL and the TUI share the rules
/// without either owning the store.
///
/// Memory entries are files (`<project>/.agents/memory/*.json`), so `Edit` rewrites
/// a file body in place and `Path` shows where the entries live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryAction {
    List,
    Remove(String),
    /// Replace the body of the entry `id`. The text is everything after the id on
    /// the line, so it may contain spaces.
    Edit(String, String),
    /// The id only, for a front end that opens `$EDITOR` on the file instead of
    /// taking the new body inline.
    EditFile(String),
    Path,
}

/// What `/embed` should do with the optional embedding index.
///
/// The index is off unless `.agents/config.toml` has an `[embedding]` section, so
/// this command is also how a user finds that out: a bare `/embed` reports the
/// configuration and every kind's freshness rather than silently doing nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbedAction {
    /// `/embed` — the status of every kind plus the configuration in effect.
    Status,
    /// `/embed <kind>…` — embed whatever is stale for those kinds. `rebuild` throws
    /// the stored vectors away first, which is the only recovery from a changed
    /// model: two models' vectors are not comparable, so they cannot be mixed.
    Index {
        kinds: Vec<EmbedKind>,
        rebuild: bool,
    },
}

/// The three searchable layers, as `/embed` spells them.
///
/// A separate enum from `store::EmbeddingKind` because `commands` does not depend on
/// `store`'s internals for a word a user types, and because the words a user wants
/// are `transcript`/`notes`/`memory` rather than the storage spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedKind {
    Transcript,
    Notes,
    Memory,
}

impl EmbedKind {
    pub fn parse(word: &str) -> Option<Self> {
        match word.trim().to_ascii_lowercase().as_str() {
            "transcript" | "messages" | "recall" | "chat" => Some(Self::Transcript),
            "notes" | "note" => Some(Self::Notes),
            "memory" | "memories" => Some(Self::Memory),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Transcript => "transcript",
            Self::Notes => "notes",
            Self::Memory => "memory",
        }
    }

    /// Every kind, in the order a bare `/embed all` indexes them.
    ///
    /// The transcript is deliberately last: it is thousands of rows billed per token,
    /// while notes and memory are tens. A user who typed `all` meant "everything"
    /// but should see the cheap half finish first.
    pub const ALL: [Self; 3] = [Self::Notes, Self::Memory, Self::Transcript];
}

impl EmbedAction {
    /// Parses the remainder of the line after `/embed`.
    ///
    /// No argument means [`EmbedAction::Status`] rather than "index everything":
    /// embedding costs money per token, and a bare command is the one a curious user
    /// types first.
    pub fn parse(rest: &str) -> Self {
        let mut kinds = Vec::new();
        let mut rebuild = false;
        let mut all = false;
        let mut unknown = Vec::new();
        for word in rest.split_whitespace() {
            match word.to_ascii_lowercase().as_str() {
                "--rebuild" | "rebuild" => rebuild = true,
                "all" | "everything" => all = true,
                other => match EmbedKind::parse(other) {
                    Some(kind) => {
                        if !kinds.contains(&kind) {
                            kinds.push(kind);
                        }
                    }
                    None => unknown.push(word.to_string()),
                },
            }
        }
        if all {
            kinds = EmbedKind::ALL.to_vec();
        } else {
            // Sorted into the canonical order rather than the typed order, and this is
            // the parser's job so both front ends inherit it. Indexing is billed per
            // token and the transcript is thousands of rows while notes and memory are
            // tens, so `transcript notes memory` must still do the cheap half first.
            kinds.sort_by_key(|kind| EmbedKind::ALL.iter().position(|k| k == kind).unwrap_or(0));
        }
        // An unrecognised word yields no kinds, which the caller reports as usage
        // rather than as "nothing to do": silently indexing nothing would read as a
        // successful empty run.
        let _ = unknown;
        if kinds.is_empty() && !rebuild {
            return Self::Status;
        }
        Self::Index { kinds, rebuild }
    }
}

/// The two `/export` formats.
///
/// The type lives in `commands` because parsing decides it: a format word
/// (`/export json`) or the path's extension (`/export out.json`) both select it,
/// and the front end must not re-derive that decision. `app::transcript` uses this
/// same enum, so the writer and the parser cannot disagree about what `.md` means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Markdown,
    Json,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Markdown => "md",
            ExportFormat::Json => "json",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ExportFormat::Markdown => "Markdown",
            ExportFormat::Json => "JSON",
        }
    }

    /// Recognises a format word: `/export json`, `/export markdown`.
    pub fn parse(word: &str) -> Option<Self> {
        match word.trim().to_ascii_lowercase().as_str() {
            "json" => Some(ExportFormat::Json),
            "md" | "markdown" | "text" | "txt" => Some(ExportFormat::Markdown),
            _ => None,
        }
    }

    /// Infers the format from a path's extension, so `/export out.json` means
    /// JSON without a format word.
    pub fn from_path(path: &std::path::Path) -> Option<Self> {
        match path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("json") => Some(ExportFormat::Json),
            Some("md" | "markdown" | "txt") => Some(ExportFormat::Markdown),
            _ => None,
        }
    }
}

/// One `/export` request. The path is the rest of the line, so it may contain
/// spaces; `None` means "a default name in the launch directory".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRequest {
    pub format: ExportFormat,
    pub path: Option<PathBuf>,
}

impl ExportRequest {
    /// Parses `/export [json|markdown] [<path>]`.
    ///
    /// The first word is a format only when it is exactly a known format word;
    /// otherwise the whole remainder is the path, which is what makes
    /// `/export my notes.md` work. A path's extension chooses the format when no
    /// word does, and Markdown is the default so a bare `/export` writes something a
    /// human can read.
    pub fn parse(rest: &str) -> Self {
        let rest = rest.trim();
        if rest.is_empty() {
            return ExportRequest {
                format: ExportFormat::Markdown,
                path: None,
            };
        }
        let (first, tail) = match rest.split_once(char::is_whitespace) {
            Some((first, tail)) => (first, tail.trim()),
            None => (rest, ""),
        };
        if let Some(format) = ExportFormat::parse(first) {
            return ExportRequest {
                format,
                path: if tail.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(tail))
                },
            };
        }
        let path = PathBuf::from(rest);
        ExportRequest {
            format: ExportFormat::from_path(&path).unwrap_or(ExportFormat::Markdown),
            path: Some(path),
        }
    }
}

/// What `/schedule` should do. Parsed here so the REPL and the TUI share the
/// verbs and the argument rules; the store and the model request stay with the
/// caller.
///
/// Deliberately not a "run this job" toy: `Run` carries only the name, and the
/// caller resolves it, because running a job is the same operation `--run-schedules`
/// performs and there must be exactly one implementation of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleAction {
    List,
    /// Create a job. The rules file is read by the caller (it needs the filesystem
    /// and `store::validate_rules`), so this carries the path, not the text.
    Add {
        name: String,
        mode: Option<String>,
        every_minutes: Option<i64>,
        task: Option<String>,
        rules_path: Option<PathBuf>,
    },
    Remove(String),
    Enable(String),
    Disable(String),
    /// Run a job now, ignoring whether it is due. Carries the job name.
    Run(String),
    /// Show a job's recorded runs; `limit` is how many.
    Log {
        name: String,
        limit: usize,
    },
    /// A verb this version does not know, with the text the user typed.
    Unknown(String),
}

/// How many runs `/schedule log` prints when the user does not say.
pub const DEFAULT_SCHEDULE_LOG_RUNS: usize = 10;

impl ScheduleAction {
    /// Parses the text after `/schedule`.
    ///
    /// The name is the first bare word; everything after it is `key=value` pairs, and a
    /// `task=` value may be quoted so it can contain spaces. A malformed pair is an
    /// error rather than being ignored: a user who typed `every=30m` expects to be told
    /// it is not a number of minutes, not to get a daily job.
    pub fn parse(rest: &str) -> Self {
        let rest = rest.trim();
        if rest.is_empty() {
            return ScheduleAction::List;
        }
        let (verb, tail) = match rest.split_once(char::is_whitespace) {
            Some((verb, tail)) => (verb, tail.trim()),
            None => (rest, ""),
        };
        let mut words = tail.split_whitespace();
        let name = || {
            words
                .clone()
                .next()
                .map(|word| word.to_string())
                .unwrap_or_default()
        };
        match verb {
            "list" => ScheduleAction::List,
            "add" => Self::parse_add(tail),
            "remove" => named(tail).map_or_else(
                || ScheduleAction::Unknown("usage: /schedule remove <name>".to_string()),
                ScheduleAction::Remove,
            ),
            "enable" => named(tail).map_or_else(
                || ScheduleAction::Unknown("usage: /schedule enable <name>".to_string()),
                ScheduleAction::Enable,
            ),
            "disable" => named(tail).map_or_else(
                || ScheduleAction::Unknown("usage: /schedule disable <name>".to_string()),
                ScheduleAction::Disable,
            ),
            "run" => named(tail).map_or_else(
                || {
                    ScheduleAction::Unknown(
                        "usage: /schedule run <name> — run a job now, whether or not it is due"
                            .to_string(),
                    )
                },
                ScheduleAction::Run,
            ),
            "log" => match name() {
                name if name.is_empty() => {
                    ScheduleAction::Unknown("usage: /schedule log <name> [<runs>]".to_string())
                }
                name => {
                    let limit = words
                        .nth(1)
                        .and_then(|word| word.parse::<usize>().ok())
                        .unwrap_or(DEFAULT_SCHEDULE_LOG_RUNS)
                        .clamp(1, 100);
                    ScheduleAction::Log { name, limit }
                }
            },
            _ => ScheduleAction::Unknown(format!(
                "unknown /schedule command '{}'. Try /schedule list, add, remove, enable, \
                 disable, run, or log.",
                verb
            )),
        }
    }

    /// Parses `add <name> [key=value]...`.
    fn parse_add(tail: &str) -> ScheduleAction {
        let Some((name, rest)) = tail.split_once(char::is_whitespace) else {
            return if tail.trim().is_empty() {
                usage_add()
            } else {
                ScheduleAction::Add {
                    name: tail.trim().to_string(),
                    mode: None,
                    every_minutes: None,
                    task: None,
                    rules_path: None,
                }
            };
        };
        let name = name.trim().to_string();
        let mut mode = None;
        let mut every_minutes = None;
        let mut task = None;
        let mut rules_path = None;
        let Some(settings) = pairs(rest.trim()) else {
            return ScheduleAction::Unknown(format!(
                "unbalanced quotes in '{}'. Close the value, as in task=\"review the diff\"",
                rest.trim()
            ));
        };
        for pair in settings {
            let Some((key, value)) = pair.split_once('=') else {
                return ScheduleAction::Unknown(format!(
                    "'{}' is not a setting. Use key=value: mode=propose, every=1440, \
                     task=\"...\", rules=/path/to/rules.json",
                    pair
                ));
            };
            let value = unquote(value.trim());
            match key.trim() {
                "mode" => mode = Some(value),
                "every" => match value.parse::<i64>() {
                    Ok(minutes) => every_minutes = Some(minutes),
                    Err(_) => {
                        return ScheduleAction::Unknown(format!(
                            "every={} is not a number of minutes; write every=30 for half hourly",
                            value
                        ));
                    }
                },
                "task" => task = Some(value),
                "rules" => rules_path = Some(PathBuf::from(value)),
                other => {
                    return ScheduleAction::Unknown(format!(
                        "unknown setting '{}'; /schedule add understands mode, every, task, \
                         and rules",
                        other
                    ));
                }
            }
        }
        ScheduleAction::Add {
            name,
            mode,
            every_minutes,
            task,
            rules_path,
        }
    }
}

/// The name after a verb that takes only a name.
fn named(tail: &str) -> Option<String> {
    let name = tail.split_whitespace().next()?.to_string();
    if name.is_empty() { None } else { Some(name) }
}

fn usage_add() -> ScheduleAction {
    ScheduleAction::Unknown(
        "usage: /schedule add <name> [mode=propose|apply] [every=<minutes>] \
         [task=\"...\"] [rules=<path>]. The default is the dream pass, propose-only, \
         daily."
            .to_string(),
    )
}

/// Splits `key=value` settings, keeping a quoted value such as `task="review it"`
/// together.
///
/// Returns `None` when a quote is never closed. That is deliberate: silently
/// dropping the unterminated remainder would create a job whose task is the first
/// half of what the user wrote, and the user would only find out when it ran.
fn pairs(text: &str) -> Option<Vec<String>> {
    let mut pairs = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for character in text.chars() {
        match quote {
            Some(open) => {
                current.push(character);
                if character == open {
                    quote = None;
                }
            }
            None if character == '"' || character == '\'' => {
                quote = Some(character);
                current.push(character);
            }
            None if character.is_whitespace() => {
                if !current.is_empty() {
                    pairs.push(std::mem::take(&mut current));
                }
            }
            None => current.push(character),
        }
    }
    if quote.is_some() {
        return None;
    }
    if !current.is_empty() {
        pairs.push(current);
    }
    Some(pairs)
}

/// Strips one layer of matching quotes, so `task="review it"` stores `review it`.
fn unquote(value: &str) -> String {
    let bytes = value.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' || first == b'\'') && first == last {
            return value[1..value.len() - 1].to_string();
        }
    }
    value.to_string()
}

/// What `/cost` should do. Parsed here so both front ends agree on the verbs and
/// so an unknown one is a usage message rather than a silently narrower report.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CostAction {
    /// This session's recorded requests.
    #[default]
    Session,
    /// Every request in this database.
    Total,
    /// The price table in effect, and where it came from.
    Prices,
    /// A verb this version does not know, with the text the user typed.
    Unknown(String),
}

/// What `/admin` should print.
///
/// Parsed here so both front ends agree, and so a typo is a usage message rather
/// than a narrower report the user did not ask for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AdminAction {
    /// Whether administration is enabled, and the newest requests.
    #[default]
    Status,
    /// More of the newest requests.
    History,
    /// A verb this version does not know, with the message to print.
    Unknown(String),
}

impl AdminAction {
    /// Parses the text after `/admin`.
    pub fn parse(rest: &str) -> Self {
        match rest.trim() {
            "" | "status" | "show" => AdminAction::Status,
            "history" | "log" | "requests" => AdminAction::History,
            other => AdminAction::Unknown(format!(
                "unknown /admin command '{}'. Try /admin or /admin history.",
                other
            )),
        }
    }
}

impl CostAction {
    /// Parses the text after `/cost`.
    ///
    /// Bare `/cost` is the session, because that is the number a user wants while
    /// working; `total` is the database, which is the number a quota makes urgent.
    pub fn parse(rest: &str) -> Self {
        match rest.trim() {
            "" | "session" | "here" => CostAction::Session,
            "total" | "all" | "database" | "db" => CostAction::Total,
            "price" | "prices" | "rates" => CostAction::Prices,
            other => CostAction::Unknown(format!(
                "unknown /cost command '{}'. Try /cost, /cost total, or /cost prices.",
                other
            )),
        }
    }
}

/// What `/mcp` should do. Parsed here so the REPL and the TUI share the rules
/// without either owning the registry client or the manifest directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpAction {
    Search(String),
    Inspect(String),
    /// Install, into the tree named by `global`: `~/.agents/mcp/` when true and
    /// the project's `.agents/mcp/` when false.
    Add {
        name: String,
        global: bool,
    },
    List,
    Remove(String),
    Unknown(String),
}

/// One `/loop` request: the task plus the number of turns it may take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopRequest {
    pub task: String,
    pub max_iterations: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Compact,
    Memory(MemoryAction),
    Dream,
    /// `/memorize <task>` — consolidate and prune memory against this session.
    Memorize(String),
    /// `/clear` — write `HANDOFF.md`, then start a fresh session.
    Clear,
    Rewind,
    Init,
    /// `/doctor` — run the local diagnostics plus the model probe.
    Doctor,
    Workflow(WorkflowCommand),
    /// `/embed [<kind>…] [--rebuild]` — index the optional semantic search layer.
    /// Carries the parsed request only; the store, the provider key and the HTTP
    /// client stay with the caller.
    Embed(EmbedAction),
    /// `/export [json|markdown] [<path>]` — write this transcript somewhere.
    Export(ExportRequest),
    /// `/import <path>` — load an exported transcript into a new session.
    Import(PathBuf),
    Review(Option<String>),
    Loop(LoopRequest),
    Stream(ToggleArg),
    Thinking(ToggleArg),
    Effort(String),
    History,
    Sessions,
    Skill(SkillSubcommand),
    Agent(AgentSubcommand),
    Mcp(McpAction),
    /// `/schedule [list|add|remove|enable|disable|run|log]` — manage the jobs
    /// `--schedule-add` defines. Carries the parsed action only; the store and the
    /// model request stay with the caller.
    Schedule(ScheduleAction),
    /// `/cost [total|prices]` — what this session (or this database) has spent.
    /// Carries the parsed scope only; the store and the price table stay with the
    /// caller.
    Cost(CostAction),
    /// `/admin [status|history]` — whether administrative requests are enabled,
    /// and the audit trail. Carries the parsed scope only; the store and the
    /// settings stay with the caller.
    Admin(AdminAction),
    /// `/decide <n>` — answer the pending question with option `n` (0 = show it).
    Decide(usize),
    New,
    Help,
    Provider,
    Models,
    Unknown(String),
}

/// A subcommand of `/skill`. The canonical form is `/skill:<name>`, with
/// optional trailing text.
///
/// Anything after the name that is not a management verb (`show`/`edit`/
/// `remove`) is a **task**, which is the point of the command: `/skill:review
/// check the diff` runs the turn under that skill instead of merely printing
/// its file. Bare `/skill:<name>` still shows the file, so reading one is
/// unchanged and a skill never disappears behind the new behaviour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillSubcommand {
    /// `/skill list` — every installed skill.
    List,
    /// `/skill add <name>` — create a skill after selecting its scope.
    Add(String),
    /// `/skill:<name>` (or `show`/`use`/`load`) — read a skill's `SKILL.md`.
    Show(String),
    /// `/skill:<name> edit` — open it in `$EDITOR`.
    Edit(String),
    /// `/skill:<name> remove` — delete it after confirmation.
    Remove(String),
    Invoke(String, String),
}

/// Commands are parsed and partly executed here, but `/compact` needs a model
/// request, so the caller runs it with its own client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handled {
    Done,
    Compact,
    /// Curate stale notes into memory; the caller owns the model request and the
    /// store, `commands` owns only the parsing.
    Dream,
    /// Consolidate and prune memory against this session's work. Carries the task
    /// text verbatim (it may contain spaces), because it decides which terms the
    /// gather stage searches for.
    Memorize(String),
    /// Write `HANDOFF.md` and start a fresh session. The caller owns the turn that
    /// revises the file and the session reset, because both need its chat client.
    Clear,
    /// Show or prune curated memory; the caller owns the store.
    Memory(MemoryAction),
    New,
    /// Create a skill after the front end asks for project/global scope.
    SkillAdd(String),
    /// Activate an agent; the caller applies its system prompt (and possibly
    /// recreates the session if model/provider differ). Carries the agent name.
    AgentActivated(String),
    /// Create an agent; the caller prompts for its fields.
    AgentAdd(String),
    /// Edit an agent; the caller prompts for its fields.
    AgentEdit(String),
    /// Show the provider menu. The caller owns `~/.agents/config.json` and the
    /// HTTP client, so it can add a provider, list its models, and apply the
    /// selection to a new session.
    Provider,
    /// List the current provider's models; the caller owns the HTTP client.
    Models,
    /// Initialize project instructions in the current directory.
    Init,
    /// Run the local diagnostics and the model reachability probe; the caller
    /// owns the HTTP client and the provider key.
    Doctor,
    /// Save a reviewed draft that `/workflow add` proposed. The caller runs the
    /// confirmation and the write, because both need a person and a directory.
    WorkflowDraft {
        name: String,
        draft: WorkflowDraft,
    },
    /// Open a saved workflow for editing: the caller owns `$EDITOR` and the
    /// terminal release the TUI needs.
    WorkflowEdit(Workflow),
    /// Delete a workflow after a `y`, carried as the validated name.
    WorkflowRemove(String),
    /// Replay a saved recipe through the ordinary turn path.
    WorkflowInvoke(WorkflowInvocation),
    /// Index the optional semantic search layer, or report its status. The caller
    /// owns the store, the embedding endpoint and the HTTP client.
    Embed(EmbedAction),
    /// Write this transcript to a file; the caller owns the live history and the
    /// launch directory.
    Export(ExportRequest),
    /// Start a new session from an exported transcript; the caller owns the
    /// store, the current provider, and adopting the new session.
    Import(PathBuf),
    /// Review code at the given path; the caller owns the HTTP client and reads
    /// the target files, then sends a review request to the model.
    Review(Option<String>),
    /// Work a task across several turns until it reports done or the cap is hit.
    /// The caller owns the HTTP client and the turn runner.
    Loop(LoopRequest),
    /// Run one turn with an installed skill's instructions in force. The caller
    /// owns the chat client and the turn runner, so `commands` only reads the
    /// skill and composes the prompt.
    SkillInvoke(SkillInvocation),
    /// Discover or install an MCP server from the Official MCP Registry; the
    /// caller owns `reqwest` and the manifest directory.
    Mcp(McpAction),
    /// List, create, run, or inspect scheduled jobs; the caller owns the store and
    /// the model request a run needs.
    Schedule(ScheduleAction),
    /// Report token usage and its estimated cost; the caller owns the store and
    /// reads the price table from the project config.
    Cost(CostAction),
    /// Report administrative-request settings and their audit trail; the caller
    /// owns the store and the user's config file.
    Admin(AdminAction),
    /// Answer the pending decision: `n` is the 1-based option number, and
    /// `0`/`None` means "show what is waiting". The caller owns the decision
    /// store and calls `decision::decision_api()`.
    Decide(usize),
}

impl Command {
    /// Parses `/decide <n>`: `n` is the 1-based **option number** of the pending
    /// question (the numbering `decision_ask` prints). Returns 0 when the argument
    /// is missing, zero, or non-numeric, which means "show what is pending" — the
    /// front end prints the question and its numbered options, so the numbering can
    /// be discovered rather than remembered.
    fn parse_decide(mut parts: std::str::SplitWhitespace<'_>) -> usize {
        match parts
            .next()
            .and_then(|number| number.parse::<usize>().ok())
            .filter(|&n| n > 0)
        {
            Some(n) => n,
            None => 0,
        }
    }

    /// Parses an input line that starts with `/`; returns `None` for normal prompts.
    pub fn parse(input: &str) -> Option<Self> {
        if !input.starts_with('/') {
            return None;
        }
        let mut parts = input.split_whitespace();
        let name = parts.next()?;
        let command = match name {
            "/compact" => Command::Compact,
            "/dream" => Command::Dream,
            // Kept verbatim: it becomes a prompt and a model reads the line breaks.
            "/memorize" => Command::Memorize(input[name.len()..].trim().to_string()),
            "/clear" => Command::Clear,
            "/memory" => {
                // The body of `/memory edit` may contain spaces, so it stays unsplit.
                let rest = input[name.len()..].trim_start();
                let (verb, tail) = match rest.split_once(char::is_whitespace) {
                    Some((verb, tail)) => (Some(verb), tail.trim_start()),
                    None if rest.is_empty() => (None, ""),
                    None => (Some(rest), ""),
                };
                Command::Memory(MemoryAction::parse(verb, tail))
            }
            "/rewind" => Command::Rewind,
            "/init" => Command::Init,
            "/doctor" => Command::Doctor,
            // The whole remainder, unsplit: several kinds plus a flag.
            "/embed" => Command::Embed(EmbedAction::parse(&input[name.len()..])),
            // The whole remainder: a path may contain spaces.
            "/export" => Command::Export(ExportRequest::parse(&input[name.len()..])),
            "/import" => Command::Import(PathBuf::from(input[name.len()..].trim())),
            "/review" => Command::Review(parts.next().map(|p| p.to_string())),
            "/loop" => Command::Loop(LoopRequest::parse(input[name.len()..].trim_start())),
            "/stream" => Command::Stream(ToggleArg::parse(parts.next())),
            "/thinking" => Command::Thinking(ToggleArg::parse(parts.next())),
            "/effort" => Command::Effort(parts.next().unwrap_or_default().to_string()),
            "/history" => Command::History,
            "/sessions" => Command::Sessions,
            n if n == "/skill" || n.starts_with("/skill:") => {
                Command::Skill(SkillSubcommand::parse(input, n))
            }
            n if n == "/workflow" || n.starts_with("/workflow:") => {
                let rest = &input["/workflow".len()..];
                Command::Workflow(WorkflowCommand::parse(rest))
            }
            "/new" => Command::New,
            "/help" => Command::Help,
            "/provider" => Command::Provider,
            "/models" => Command::Models,
            "/mcp" => Command::Mcp(McpAction::parse(parts)),
            // The whole remainder, unsplit: `task="review the diff"` contains spaces.
            "/schedule" => Command::Schedule(ScheduleAction::parse(&input[name.len()..])),
            "/cost" => Command::Cost(CostAction::parse(&input[name.len()..])),
            "/admin" => Command::Admin(AdminAction::parse(&input[name.len()..])),
            "/agents" => Command::Agent(AgentSubcommand::parse(parts)),
            "/decide" => Command::Decide(Command::parse_decide(parts)),
            other => Command::Unknown(other.to_string()),
        };
        Some(command)
    }
}

impl SkillSubcommand {
    /// Parses the `/skill` family.
    ///
    /// Two spellings reach here: `/skill:<name>` (name attached to the command word)
    /// and `/skill <name>` (name as the next word). The rest of the line is then
    /// either a management verb or a task:
    ///
    /// - nothing → `Show`, so reading a skill is unchanged;
    /// - `show`/`use`/`load` → `Show`, the aliases the earlier design needed;
    /// - `edit`/`remove` → those verbs, but **only when nothing follows them**, so a
    ///   task that happens to begin with "remove" is not swallowed;
    /// - anything else → `Invoke(name, task)`, the whole remainder verbatim.
    ///
    /// The task keeps its original spacing (`input` is sliced, not re-joined from
    /// `split_whitespace`), because it becomes a prompt and a model reads the line
    /// breaks.
    pub fn parse(input: &str, head: &str) -> Self {
        let rest = input[head.len()..].trim_start();
        if head == "/skill" {
            if rest.eq_ignore_ascii_case("add") {
                return SkillSubcommand::Add(String::new());
            }
            if let Some(tail) = rest.strip_prefix("add ") {
                return SkillSubcommand::Add(tail.trim().to_string());
            }
        }
        let (name, rest) = match head.strip_prefix("/skill:") {
            Some(attached) if !attached.is_empty() => (attached.to_string(), rest),
            _ => match rest.split_once(char::is_whitespace) {
                Some((name, tail)) => (name.to_string(), tail.trim_start()),
                None => (rest.to_string(), ""),
            },
        };

        if name.is_empty() {
            return SkillSubcommand::List;
        }
        if rest.is_empty() {
            return if name.eq_ignore_ascii_case("list") {
                SkillSubcommand::List
            } else {
                SkillSubcommand::Show(name)
            };
        }

        // A verb only wins as the last word, so a task may begin with one.
        let (verb, tail) = match rest.split_once(char::is_whitespace) {
            Some((verb, tail)) => (verb, tail.trim_start()),
            None => (rest, ""),
        };
        if tail.is_empty() {
            if verb.eq_ignore_ascii_case("show")
                || verb.eq_ignore_ascii_case("use")
                || verb.eq_ignore_ascii_case("load")
            {
                return SkillSubcommand::Show(name);
            }
            if verb.eq_ignore_ascii_case("edit") {
                return SkillSubcommand::Edit(name);
            }
            if verb.eq_ignore_ascii_case("remove") {
                return SkillSubcommand::Remove(name);
            }
        }
        SkillSubcommand::Invoke(name, rest.to_string())
    }
}

/// One `/skill` invocation: which skill, read from disk, plus the task the user
/// wants done under it.
///
/// A skill is only an instruction file, so "using" one means putting its text in
/// front of a model. This type is the resolved, ready-to-prompt form — the
/// front end only has to run a turn with [`SkillInvocation::prompt`] and show
/// [`SkillInvocation::display`] in the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillInvocation {
    /// The resolved skill name, after loose matching (never the abbreviation the
    /// user typed).
    pub name: String,
    /// The task text, verbatim, with its own line breaks kept.
    pub task: String,
    /// The absolute `SKILL.md` path, so the model can read sibling files a skill
    /// ships with (scripts, references) and the user can see what was loaded.
    pub path: PathBuf,
    /// The file's contents, front matter included: the metadata is harmless
    /// context and stripping it would mean re-implementing the front-matter
    /// parser here.
    pub instructions: String,
}

/// What closes a `<skill>` block, defused inside the body.
const SKILL_BLOCK_CLOSERS: &[&str] = &["skill"];

impl SkillInvocation {
    /// The user message the model receives.
    ///
    /// Ordered instructions-then-task because the task is the last thing read,
    /// and scoped explicitly: a skill is a *procedure*, not a permission grant,
    /// so it cannot override the session's rules or the project's `AGENTS.md`.
    /// The absolute path is included because a skill may ship sibling files, and
    /// `read_file` on them is already allowed by `skill_read_rules`.
    pub fn prompt(&self) -> String {
        let mut out = format!(
            "The user invoked the skill `{}` with the task below. Follow the skill's \
             instructions while you do it: they describe how this kind of work is done here, so \
             they take precedence over your general habits for it. They do not grant any \
             capability — this session's permission rules and the project's AGENTS.md still \
             apply, and a tool they suggest may still be denied.\n\n\
             <skill name=\"{name}\" path=\"{path}\">\n",
            self.name,
            name = self.name,
            path = self.path.display(),
        );
        out.push_str(&defuse(&self.instructions, SKILL_BLOCK_CLOSERS));
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("</skill>\n\nTask:\n");
        out.push_str(self.task.trim());
        // The directory is named so the model does not have to guess whether it may
        // read the helper files a skill ships with.
        out.push_str(&format!(
            "\n\nThe skill's directory is `{}`; read files beside it with `read_file` if the \
             instructions refer to them. If the task needs no work beyond answering, answer it \
             directly. If it means reading many files, you may delegate it with the `subagent` \
             tool, passing these instructions on in the child's task.",
            self.path
                .parent()
                .map(|dir| dir.display().to_string())
                .unwrap_or_else(|| self.path.display().to_string())
        ));
        out
    }

    /// The one line shown in the transcript for this turn.
    ///
    /// The transcript is the user's record, so it names the skill and shortens
    /// the task instead of pasting the whole `SKILL.md` back at them.
    pub fn display(&self) -> String {
        let task = self.task.split_whitespace().collect::<Vec<_>>().join(" ");
        let task = if task.chars().count() > 80 {
            format!("{}…", task.chars().take(79).collect::<String>())
        } else {
            task
        };
        if task.is_empty() {
            format!("/skill:{}", self.name)
        } else {
            format!("/skill:{} {}", self.name, task)
        }
    }

    /// Replaces the task, keeping the skill.
    ///
    /// The front end owns `@`-mention expansion (it needs the launch directory),
    /// and it must expand only the *task*: a `SKILL.md` is prose a user wrote,
    /// and `@media` or a decorator in a code sample there is not a mention.
    /// Rebuilding through `resolve_invocation` would re-read the file; this just
    /// drops the expanded task in.
    pub fn with_task(mut self, task: impl Into<String>) -> Self {
        self.task = task.into();
        self
    }
}

/// Keeps skill text from closing the block that carries it, the same way
/// `mentions::expand` defuses an attached agent prompt: a `</skill>` inside a
/// `SKILL.md` would otherwise make the rest of the file read as prose from the
/// harness rather than as that skill's own text.
fn defuse(text: &str, closing_tags: &[&str]) -> String {
    let mut out = text.to_string();
    for tag in closing_tags {
        out = out.replace(&format!("</{tag}>"), &format!("&lt;/{tag}>"));
    }
    out
}

/// Renders one `/skill` subcommand. `Show` and `List` are read-only, so they
/// produce text; `Edit`/`Remove` mutate the skills directory, so the caller runs
/// them (it owns the confirmation prompt and the editor process). `Invoke` is
/// handed back whole, because running a turn needs the caller's chat client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillReport {
    Info(String),
    Error(String),
    Add(String),
    Edit(String, SkillScope),
    Remove(String, SkillScope),
    Invoke(SkillInvocation),
}

impl SkillSubcommand {
    pub fn report_scoped(&self, project: &SkillStore, global: &SkillStore) -> SkillReport {
        match self {
            SkillSubcommand::Add(name) => SkillReport::Add(name.clone()),
            SkillSubcommand::Invoke(requested, task) => {
                SkillStore::resolve_invocation_scoped(project, global, requested, task)
                    .map(SkillReport::Invoke)
                    .unwrap_or_else(SkillReport::Error)
            }
            SkillSubcommand::List => {
                let mut list = project.list().unwrap_or_default();
                let project_names: Vec<_> = list.iter().map(|s| s.name.clone()).collect();
                list.extend(
                    global
                        .list()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|s| !project_names.contains(&s.name)),
                );
                list.sort_by(|a, b| a.name.cmp(&b.name));
                SkillReport::Info(global.list_text(&list))
            }
            _ => {
                let requested = match self {
                    SkillSubcommand::Show(n)
                    | SkillSubcommand::Edit(n)
                    | SkillSubcommand::Remove(n) => n,
                    _ => unreachable!(),
                };
                let found = project.matches(requested).unwrap_or_default();
                let (store, scope, matches) = if !found.is_empty() {
                    (project, SkillScope::Project, found)
                } else {
                    (
                        global,
                        SkillScope::Global,
                        global.matches(requested).unwrap_or_default(),
                    )
                };
                if matches.len() != 1 {
                    return SkillReport::Error(if matches.is_empty() {
                        format!("No skill named '{}'. Run /skill list.", requested)
                    } else {
                        format!(
                            "'{}' matches {} skills: {}",
                            requested,
                            matches.len(),
                            matches.join(", ")
                        )
                    });
                }
                let name = matches[0].clone();
                match self {
                    SkillSubcommand::Show(_) => store
                        .read(&name)
                        .map(|body| {
                            SkillReport::Info(format!(
                                "\\n=== Skill: {} [{}] ===\\n{}",
                                name,
                                if scope == SkillScope::Project {
                                    "project"
                                } else {
                                    "global"
                                },
                                body
                            ))
                        })
                        .unwrap_or_else(|e| {
                            SkillReport::Error(format!("Could not read skill: {e:#}"))
                        }),
                    SkillSubcommand::Edit(_) => SkillReport::Edit(name, scope),
                    SkillSubcommand::Remove(_) => SkillReport::Remove(name, scope),
                    _ => unreachable!(),
                }
            }
        }
    }

    /// Applies this subcommand against `skills`. Never prints, so the REPL and the
    /// TUI can present the result their own way.
    pub fn report(&self, skills: &SkillStore) -> SkillReport {
        match self {
            SkillSubcommand::Add(_) => SkillReport::Error(
                "Skill creation requires choosing a scope in the front end.".to_string(),
            ),
            SkillSubcommand::List => match skills.list() {
                Ok(listed) => SkillReport::Info(skills.list_text(&listed)),
                Err(error) => SkillReport::Error(format!("Could not list skills: {:#}", error)),
            },
            SkillSubcommand::Show(requested) => match skills.resolve(requested) {
                Err(message) => SkillReport::Error(message),
                Ok(name) => match skills.read(&name) {
                    Ok(content) => {
                        SkillReport::Info(format!("\n=== Skill: {} ===\n{}", name, content))
                    }
                    Err(error) => {
                        SkillReport::Error(format!("Could not read skill '{}': {:#}", name, error))
                    }
                },
            },
            SkillSubcommand::Edit(requested) => match skills.resolve(requested) {
                Err(message) => SkillReport::Error(message),
                Ok(name) => SkillReport::Edit(name, SkillScope::Global),
            },
            SkillSubcommand::Remove(requested) => match skills.resolve(requested) {
                Err(message) => SkillReport::Error(message),
                Ok(name) => SkillReport::Remove(name, SkillScope::Global),
            },
            SkillSubcommand::Invoke(requested, task) => {
                match skills.resolve_invocation(requested, task) {
                    Ok(invocation) => SkillReport::Invoke(invocation),
                    Err(message) => SkillReport::Error(message),
                }
            }
        }
    }
}

impl McpAction {
    /// Parses `/mcp <subcommand> <name>` space-separated, consistent with
    /// `/agents add x`. Bare `/mcp` (no subcommand) is a usage error, so it maps to
    /// `Unknown` with a message naming the five subcommands.
    ///
    /// `/mcp add` accepts `--global` (or the bare word `global`) in either position,
    /// because a flag is normally written before the thing it modifies but typing
    /// `/mcp add <name> --global` is the natural mistake to make.
    pub fn parse(mut parts: std::str::SplitWhitespace<'_>) -> Self {
        match parts.next() {
            Some("search") => match parts.next() {
                Some(term) => McpAction::Search(term.to_string()),
                None => McpAction::Unknown("/mcp search <term>: missing search term".to_string()),
            },
            Some("inspect") => match parts.next() {
                Some(name) => McpAction::Inspect(name.to_string()),
                None => McpAction::Unknown("/mcp inspect <name>: missing server name".to_string()),
            },
            Some("add") => {
                let mut global = false;
                let mut name: Option<String> = None;
                for word in parts {
                    match word {
                        "--global" | "global" => global = true,
                        "--project" | "project" => global = false,
                        other if name.is_none() => name = Some(other.to_string()),
                        other => {
                            return McpAction::Unknown(format!(
                                "/mcp add: unexpected '{other}'. Usage: \
                                 /mcp add <name> [--global]"
                            ));
                        }
                    }
                }
                match name {
                    Some(name) => McpAction::Add { name, global },
                    None => McpAction::Unknown(
                        "/mcp add <name> [--global]: missing server name".to_string(),
                    ),
                }
            }
            Some("list") => McpAction::List,
            Some("remove") => match parts.next() {
                Some(name) => McpAction::Remove(name.to_string()),
                None => McpAction::Unknown("/mcp remove <name>: missing server name".to_string()),
            },
            Some(other) => McpAction::Unknown(format!(
                "/mcp: unknown subcommand '{other}'. Usage: /mcp <search|inspect|add|list|remove> <name>"
            )),
            None => McpAction::Unknown(
                "/mcp: missing subcommand. Usage: /mcp <search|inspect|add|list|remove> <name>"
                    .to_string(),
            ),
        }
    }
}

impl AgentSubcommand {
    pub fn parse(mut parts: std::str::SplitWhitespace<'_>) -> Self {
        match parts.next() {
            None => AgentSubcommand::List,
            Some("add") => match parts.next() {
                Some(name) => AgentSubcommand::Add(name.to_string()),
                None => AgentSubcommand::Unknown("/agents add <name>".to_string()),
            },
            Some("remove") => match parts.next() {
                Some(name) => AgentSubcommand::Remove(name.to_string()),
                None => AgentSubcommand::Unknown("/agents remove <name>".to_string()),
            },
            Some("show") => match parts.next() {
                Some(name) => AgentSubcommand::Show(name.to_string()),
                None => AgentSubcommand::Unknown("/agents show <name>".to_string()),
            },
            Some("edit") => match parts.next() {
                Some(name) => AgentSubcommand::Edit(name.to_string()),
                None => AgentSubcommand::Unknown("/agents edit <name>".to_string()),
            },
            Some(name) => AgentSubcommand::Activate(name.to_string()),
        }
    }
}

impl MemoryAction {
    /// Parses `/memory`'s optional argument. `Done`-style errors are avoided by
    /// returning an explicit `List` for an unknown word: printing help is friendlier
    /// than failing a command whose only real argument is an id.
    ///
    /// `rest` holds everything after the subcommand verb, unsplit, because an edited
    /// body contains spaces: `/memory edit abc123 the build is quiet`.
    pub fn parse(sub: Option<&str>, rest: &str) -> Self {
        let rest = rest.trim();
        match sub {
            Some("remove") => match rest.split_whitespace().next() {
                Some(id) => MemoryAction::Remove(id.to_string()),
                None => MemoryAction::List,
            },
            Some("path") => MemoryAction::Path,
            Some("edit") => match rest.split_once(char::is_whitespace) {
                // An id with no body opens an editor rather than writing an empty body
                // over a fact the user cannot see from here. No id at all falls back to
                // the list, which is the only useful answer to a bare `/memory edit`.
                None if rest.is_empty() => MemoryAction::List,
                None => MemoryAction::EditFile(rest.to_string()),
                Some((id, body)) if id.is_empty() => {
                    MemoryAction::EditFile(body.trim().to_string())
                }
                Some((id, body)) => MemoryAction::Edit(id.to_string(), body.trim().to_string()),
            },
            _ => MemoryAction::List,
        }
    }
}

impl LoopRequest {
    /// Parses `/loop`'s arguments. The first word is an iteration cap only when it
    /// is a bare number, so a task whose first word merely contains digits ("3x
    /// flaky tests ...") is still a task rather than a truncated prompt.
    pub fn parse(rest: &str) -> Self {
        let rest = rest.trim();
        let (max_iterations, task) = match rest.split_once(char::is_whitespace) {
            Some((first, tail)) => match first.parse::<usize>() {
                Ok(value) => (value, tail.trim()),
                Err(_) => (DEFAULT_LOOP_ITERATIONS, rest),
            },
            None => match rest.parse::<usize>() {
                Ok(value) => (value, ""),
                Err(_) => (DEFAULT_LOOP_ITERATIONS, rest),
            },
        };
        LoopRequest {
            task: task.to_string(),
            max_iterations: max_iterations.clamp(1, MAX_LOOP_ITERATIONS),
        }
    }
}

/// The message for one continuation turn.
///
/// The first turn sends the task exactly as typed. This message carries the
/// whole loop protocol, so a task that finishes in its first turn only costs
/// one extra request (the model confirms with [`LOOP_DONE`]) and the stored
/// transcript does not repeat a long instruction block in every session.
pub fn loop_continuation(iteration: usize, max_iterations: usize) -> String {
    format!(
        "[loop {iteration}/{max_iterations}] Continue the task autonomously until it is fully \
         complete. Do not ask the user questions and do not stop to summarize instead of \
         acting. If the task is already complete, reply with a line containing only {LOOP_DONE} \
         and nothing else."
    )
}

/// Whether a final assistant message reports the loop complete.
///
/// Only the last non-empty line counts. A model that repeats the instruction
/// ("I will finish with LOOP_DONE") in its plan must not end the loop early,
/// so a marker anywhere else in the message is deliberately ignored. Light
/// Markdown decoration around the marker is accepted because models often bold
/// or backtick it.
pub fn loop_is_done(answer: &str) -> bool {
    answer
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| {
            let trimmed = line.trim().trim_matches(|c: char| {
                c.is_whitespace()
                    || matches!(c, '*' | '_' | '`' | '#' | '"' | '\'' | '.' | '!' | ':')
            });
            trimmed.eq_ignore_ascii_case(LOOP_DONE)
        })
}

/// Whether two final answers say the same thing, whitespace and case aside.
///
/// The runner only consults this when the turn made no tool calls: two
/// identical no-op answers mean another turn would just repeat the request.
pub fn loop_is_stuck(previous: Option<&str>, current: &str) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    normalize_loop_answer(previous) == normalize_loop_answer(current)
}

fn normalize_loop_answer(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

impl ToggleArg {
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            None => ToggleArg::Toggle,
            Some("on" | "true" | "1") => ToggleArg::On,
            Some("off" | "false" | "0") => ToggleArg::Off,
            Some(other) => ToggleArg::Invalid(other.to_string()),
        }
    }
}

pub fn is_command(input: &str) -> bool {
    input.starts_with('/')
}

pub fn is_exit(input: &str) -> bool {
    input.eq_ignore_ascii_case("/quit")
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

/// One installed skill: its directory name plus the `description:` from the
/// `SKILL.md` front matter (empty when absent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
}

/// Scope of an installed skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillScope {
    Project,
    Global,
}

/// The installed skills, rooted at one directory (`~/.agents/skills/` by default).
///
/// The root belongs to the store rather than being re-derived per call: the
/// directory is the single fact every operation here needs, and a caller that
/// reads a skill, lists it and resolves a name must agree on where they live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillStore {
    root: PathBuf,
}

impl SkillStore {
    /// The store for `~/.agents/skills/`, which is what the binary and both front
    /// ends use.
    pub fn default() -> Result<Self> {
        let home = std::env::home_dir()
            .ok_or_else(|| anyhow::anyhow!("could not determine home directory"))?;
        Ok(Self::at(home.join(".agents").join("skills")))
    }

    /// Explicit project skills root. The caller chooses the project directory;
    /// store operations do not depend on process cwd.
    pub fn for_project(project_root: impl AsRef<std::path::Path>) -> Self {
        Self::at(project_root.as_ref().join(".agents").join("skills"))
    }

    /// Resolves a requested name against the effective project/global set.
    /// Project names shadow global names, including during loose matching.
    pub fn resolve_invocation_scoped(
        project: &Self,
        global: &Self,
        requested: &str,
        task: &str,
    ) -> std::result::Result<SkillInvocation, String> {
        let project_names: Vec<String> = project
            .list()
            .map_err(|e| format!("{e:#}"))?
            .into_iter()
            .map(|s| s.name)
            .collect();
        let global_names: Vec<String> = global
            .list()
            .map_err(|e| format!("{e:#}"))?
            .into_iter()
            .map(|s| s.name)
            .collect();
        let mut names = project_names.clone();
        names.extend(
            global_names
                .into_iter()
                .filter(|name| !project_names.contains(name)),
        );
        let matches = match_skill_names(&names, requested);
        if matches.is_empty() {
            return Err(format!(
                "No skill named '{}'. Run /skill list to see what is installed.",
                requested
            ));
        }
        if matches.len() != 1 {
            return Err(format!(
                "'{}' matches {} skills: {}. Use the full name.",
                requested,
                matches.len(),
                matches.join(", ")
            ));
        }
        let name = matches[0].clone();
        let store = if project_names.contains(&name) {
            project
        } else {
            global
        };
        let path = store.skill_path(&name).map_err(|e| format!("{e:#}"))?;
        let instructions = store
            .read(&name)
            .map_err(|e| format!("Could not read skill '{}': {e:#}", name))?;
        Ok(SkillInvocation {
            name,
            task: task.to_string(),
            path,
            instructions,
        })
    }

    /// Exact name project-first then global; returned store names the source.
    /// The returned store identifies the scope that reads/edits/removes must use.
    pub fn resolve_store(
        project: &Self,
        global: &Self,
        skill: &str,
    ) -> Result<Option<(Self, SkillScope)>> {
        agents::validate_name(skill).with_context(|| format!("invalid skill name '{}'", skill))?;
        if project.skill_path(skill)?.is_file() {
            return Ok(Some((project.clone(), SkillScope::Project)));
        }
        if global.skill_path(skill)?.is_file() {
            return Ok(Some((global.clone(), SkillScope::Global)));
        }
        Ok(None)
    }

    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    /// Creates project-local skills under `<project>/.agents/skills/<name>/`.
    pub fn create(&self, name: &str, content: &str) -> Result<PathBuf> {
        let path = self.skill_path(name)?;
        if path.exists() {
            anyhow::bail!("skill '{}' already exists at {}", name, path.display());
        }
        let dir = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("invalid skill path"))?;
        fs::create_dir_all(dir)?;
        fs::write(&path, content)?;
        Ok(path)
    }

    /// Where installed skills live.
    pub fn dir(&self) -> PathBuf {
        self.root.clone()
    }

    /// The `SKILL.md` path for a skill, rejecting names that could escape the
    /// skills directory (the same rule agent names use).
    pub fn skill_path(&self, skill: &str) -> Result<PathBuf> {
        agents::validate_name(skill).with_context(|| format!("invalid skill name '{}'", skill))?;
        Ok(self.root.join(skill).join("SKILL.md"))
    }

    /// Reads a skill's `SKILL.md`.
    pub fn read(&self, skill: &str) -> Result<String> {
        let path = self.skill_path(skill)?;
        fs::read_to_string(&path).with_context(|| format!("could not read {}", path.display()))
    }

    /// Lists installed skills, sorted by name. Directories without a readable
    /// `SKILL.md` are skipped so the list only shows usable skills.
    pub fn list(&self) -> Result<Vec<SkillInfo>> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("could not read {}", self.root.display()));
            }
        };

        let mut skills = Vec::new();
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let Ok(content) = fs::read_to_string(entry.path().join("SKILL.md")) else {
                continue;
            };
            skills.push(SkillInfo {
                description: Self::skill_description(&content),
                name,
            });
        }
        skills.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(skills)
    }

    /// Extracts `description:` from the YAML front matter at the top of a
    /// `SKILL.md`. Handles the plain and quoted single-line forms.
    fn skill_description(content: &str) -> String {
        let mut lines = content.lines();
        if lines.next().map(str::trim) != Some("---") {
            return String::new();
        }
        let mut description = String::new();
        for line in lines {
            let trimmed = line.trim();
            if trimmed == "---" {
                break;
            }
            if let Some(value) = trimmed.strip_prefix("description:") {
                description = value.trim().trim_matches(['"', '\'']).to_string();
                break;
            }
        }
        description
    }

    /// Deletes a skill directory. Returns `false` when it does not exist.
    pub fn remove(&self, skill: &str) -> Result<bool> {
        let path = self.skill_path(skill)?;
        let dir = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("invalid skill path for '{}'", skill))?;
        if !dir.is_dir() {
            return Ok(false);
        }
        fs::remove_dir_all(dir).with_context(|| format!("could not remove {}", dir.display()))?;
        Ok(true)
    }

    /// Resolves a partial skill name (or a case-insensitive match) to installed
    /// skill names: an exact name wins, otherwise a unique prefix/segment match is
    /// accepted. This keeps a long list of long names from forcing exact typing.
    fn matches(&self, skill: &str) -> Result<Vec<String>> {
        let names: Vec<String> = self.list()?.into_iter().map(|info| info.name).collect();
        Ok(match_skill_names(&names, skill))
    }

    /// Resolves a typed name to a single installed skill, listing candidates when
    /// the name is ambiguous. Keeps long skill names from needing exact typing.
    fn resolve(&self, skill: &str) -> Result<String, String> {
        let matches = self
            .matches(skill)
            .map_err(|error| format!("{:#}", error))?;
        match matches.len() {
            0 => Err(format!(
                "No skill named '{}'. Run /skill list to see what is installed.",
                skill
            )),
            1 => Ok(matches.into_iter().next().unwrap()),
            _ => Err(format!(
                "'{}' matches {} skills: {}. Use the full name, for example /skill:{}",
                skill,
                matches.len(),
                matches.join(", "),
                matches[0]
            )),
        }
    }

    /// Resolves a typed name (loosely) and reads the skill, producing the task to
    /// run. `Err` carries a sentence fit to show the user.
    pub fn resolve_invocation(
        &self,
        requested: &str,
        task: &str,
    ) -> std::result::Result<SkillInvocation, String> {
        let name = self.resolve(requested)?;
        let path = self
            .skill_path(&name)
            .map_err(|error| format!("{:#}", error))?;
        let instructions = self
            .read(&name)
            .map_err(|error| format!("Could not read skill '{}': {:#}", name, error))?;
        Ok(SkillInvocation {
            name,
            task: task.to_string(),
            path,
            instructions,
        })
    }

    /// Builds the command that opens a skill's `SKILL.md` in the user's editor,
    /// plus the file path. The caller runs it, because the TUI must release the
    /// terminal (raw mode and the alternate screen) first.
    pub fn edit_command(&self, skill: &str) -> Result<(std::process::Command, PathBuf)> {
        let path = self.skill_path(skill)?;
        if !path.is_file() {
            anyhow::bail!(
                "skill '{}' does not exist (expected {})",
                skill,
                path.display()
            );
        }
        let editor = editor_command();
        let mut command = std::process::Command::new("sh");
        command
            .arg("-c")
            .arg(format!("{} \"$1\"", editor))
            .arg("sh")
            .arg(&path);
        Ok((command, path))
    }

    /// Opens a skill's `SKILL.md` in the user's editor and returns its path.
    pub fn edit(&self, skill: &str) -> Result<PathBuf> {
        let (mut command, path) = self.edit_command(skill)?;
        let editor = editor_command();
        let status = command
            .status()
            .with_context(|| format!("could not run editor '{}'", editor))?;
        if !status.success() {
            anyhow::bail!("editor '{}' exited with {}", editor, status);
        }
        Ok(path)
    }

    /// Formats the `/skill list` table, showing the name and its description.
    pub fn list_text(&self, skills: &[SkillInfo]) -> String {
        if skills.is_empty() {
            return format!(
                "No skills installed. Add one under {}.",
                self.root.display()
            );
        }
        let width = skills
            .iter()
            .map(|skill| skill.name.len())
            .max()
            .unwrap_or(0);
        let rows: Vec<String> = skills
            .iter()
            .map(|skill| {
                let description = clip_chars(&skill.description, 70);
                if description.is_empty() {
                    format!("  {:<width$}", skill.name)
                } else {
                    format!("  {:<width$}  {}", skill.name, description)
                }
            })
            .collect();
        format!("Skills:\n{}", rows.join("\n"))
    }

    /// The installed skills, as one line for a child's prompt.
    ///
    /// A read grant nothing knows about is a capability nothing uses: a skill lives
    /// at an absolute path outside the launch directory, so a sub-agent handed one by
    /// name ("follow the `review` skill") has no way to guess where the file is.
    /// `None` when there are no skills or the directory cannot be read, so the block
    /// is simply omitted rather than telling a child to look at nothing.
    ///
    /// The leader reaches skills through `@skill:<name> <task>` (which the turn path
    /// runs) or `/skill:<name> <task>` (which the *binary* runs); a child can do
    /// neither, so naming the files is the only way to hand it one. Used for
    /// `SubagentTarget::skills`.
    pub fn hint(&self) -> Option<String> {
        let skills = self.list().ok()?;
        if skills.is_empty() {
            return None;
        }
        let names: Vec<&str> = skills.iter().map(|skill| skill.name.as_str()).collect();
        Some(format!(
            "Installed skills live in `{}` as `<name>/SKILL.md`; read one with `read_file` when your \
             task names it. Installed: {}.",
            self.root.display(),
            names.join(", ")
        ))
    }
}

fn match_skill_names(names: &[String], skill: &str) -> Vec<String> {
    let needle = skill.to_ascii_lowercase();
    if names.iter().any(|name| name == skill) {
        return vec![skill.to_string()];
    }
    let prefix: Vec<String> = names
        .iter()
        .filter(|name| name.to_ascii_lowercase().starts_with(&needle))
        .cloned()
        .collect();
    if !prefix.is_empty() {
        return prefix;
    }
    names
        .iter()
        .filter(|name| name.to_ascii_lowercase().contains(&needle))
        .cloned()
        .collect()
}

/// Picks the editor for `/skill:<name> edit`: `$VISUAL`, then `$EDITOR`, then
/// `vi`.
pub fn editor_command() -> String {
    for var in ["VISUAL", "EDITOR"] {
        if let Ok(value) = std::env::var(var) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "vi".to_string()
}

/// Prints prior turns so a resumed session doesn't start blind. The model always
/// receives the full transcript; this is only the human-visible summary.
pub fn print_history(history: &[ChatMessage]) {
    let visible: Vec<&ChatMessage> = history
        .iter()
        .filter(|message| !message.is_system())
        .collect();
    if visible.is_empty() {
        return;
    }

    println!("\n--- previous messages ---");
    let start = visible.len().saturating_sub(HISTORY_LIMIT);
    if start > 0 {
        println!("... {} earlier messages omitted ...", start);
    }

    for message in &visible[start..] {
        match message.role.as_str() {
            "user" => println!(
                "You: {}",
                clip_chars(message.content.as_deref().unwrap_or(""), HISTORY_TEXT_LIMIT)
            ),
            "assistant" => {
                if let Some(calls) = &message.tool_calls {
                    for call in calls {
                        println!(
                            "Assistant -> {}({})",
                            call.function.name,
                            clip_chars(&call.function.arguments, 120)
                        );
                    }
                }
                if let Some(content) = message.content.as_deref().filter(|c| !c.trim().is_empty()) {
                    println!("Assistant: {}", clip_chars(content, HISTORY_TEXT_LIMIT));
                }
            }
            "tool" => {
                let content = message.content.as_deref().unwrap_or("");
                let mut lines = content.lines();
                let header = lines.next().unwrap_or("");
                let body = lines.find(|line| !line.trim().is_empty()).unwrap_or("");
                let body = clip_chars(body.trim(), 200);
                if body.is_empty() {
                    println!("  {}", header);
                } else {
                    println!("  {} {}", header, body);
                }
            }
            other => println!(
                "{}: {}",
                other,
                clip_chars(message.content.as_deref().unwrap_or(""), HISTORY_TEXT_LIMIT)
            ),
        }
    }
    println!("--- end of history ---\n");
}

/// Asks a yes/no question on stdout/stdin. Blank or anything but `y`/`yes`
/// means no, so a stray Enter never deletes a skill.
fn confirm(question: &str) -> Result<bool> {
    use std::io::{BufRead, Write};
    print!("{}", question);
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// The session a command runs against: its stored options, the store that holds
/// them, and the live transcript.
///
/// The four travel together because a command that does anything but print needs
/// them all, and `handle`'s five-parameter form is what let a toggle drift.
pub struct CommandContext<'a> {
    pub options: &'a mut SessionOptions,
    pub store: &'a mut Store,
    pub session: &'a Session,
    pub history: &'a [ChatMessage],
    pub skills: SkillStore,
    pub project_skills: SkillStore,
    pub workflows: WorkflowStore,
}

impl<'a> CommandContext<'a> {
    /// Rooted at the real skills directory (`~/.agents/skills/`).
    pub fn new(
        options: &'a mut SessionOptions,
        store: &'a mut Store,
        session: &'a Session,
        history: &'a [ChatMessage],
    ) -> Result<Self> {
        Ok(Self {
            options,
            store,
            session,
            history,
            skills: SkillStore::default()?,
            project_skills: SkillStore::for_project(&session.cwd),
            workflows: WorkflowStore::default()?,
        })
    }

    /// Sets a session option and persists it, so the next request *and* the next
    /// resume both see the change.
    fn set_option(
        &mut self,
        set: &dyn Fn(&mut SessionOptions),
        label: &str,
        desired: bool,
    ) -> Result<()> {
        set(self.options);
        self.store
            .update_options(&self.session.id, &self.options.to_json())?;
        println!(
            "{}",
            if label == "Thinking" {
                match (desired, self.options.effort) {
                    (true, Some(level)) => format!("Thinking mode ON at {level}."),
                    (true, None) => "Thinking mode ON (provider default effort).".to_string(),
                    (false, Some(level)) => format!(
                        "Thinking mode OFF; saved effort {level} will be restored when turned on."
                    ),
                    (false, None) => "Thinking mode OFF.".to_string(),
                }
            } else {
                format!("{} mode {}.", label, if desired { "ON" } else { "OFF" })
            }
        );
        Ok(())
    }

    /// Applies a `/stream` argument, reporting an unusable value rather than
    /// silently ignoring it.
    fn toggle_stream(&mut self, arg: ToggleArg) -> Result<()> {
        match arg {
            ToggleArg::Toggle => {
                let desired = !self.options.stream;
                self.set_option(&|options| options.stream = desired, "Streaming", desired)
            }
            ToggleArg::On => self.set_option(&|options| options.stream = true, "Streaming", true),
            ToggleArg::Off => {
                self.set_option(&|options| options.stream = false, "Streaming", false)
            }
            ToggleArg::Invalid(value) => {
                println!("Unknown value '{}'. Usage: /stream [on|off]", value);
                Ok(())
            }
        }
    }

    /// Applies a `/thinking` argument.
    fn toggle_thinking(&mut self, arg: ToggleArg) -> Result<()> {
        match arg {
            ToggleArg::Toggle => {
                let desired = !self.options.thinking;
                self.set_option(&|options| options.thinking = desired, "Thinking", desired)
            }
            ToggleArg::On => self.set_option(&|options| options.thinking = true, "Thinking", true),
            // The level is kept, not cleared: `/thinking off` is a kill switch, and
            // `/thinking on` has to restore what it interrupted.
            ToggleArg::Off => {
                self.set_option(&|options| options.thinking = false, "Thinking", false)
            }
            ToggleArg::Invalid(value) => {
                println!("Unknown value '{}'. Usage: /thinking [on|off]", value);
                Ok(())
            }
        }
    }
}

pub fn effort_confirmation(requested: &str, thinking: bool, note: Option<&str>) -> String {
    match requested {
        "default" => "Thinking effort reset to provider default.".to_string(),
        _ => {
            let mut message = format!("Thinking effort set to {requested}.");
            if !thinking {
                message.push_str(" Thinking is OFF.");
            }
            if let Some(note) = note {
                message.push_str(&format!(" {note}."));
            }
            message
        }
    }
}

/// Handles a slash command in place, mutating and persisting the session's
/// options so the next request and the next resume both see the change.
pub fn handle(input: &str, cx: &mut CommandContext<'_>) -> Result<Handled> {
    match Command::parse(input) {
        Some(Command::Compact) => Ok(Handled::Compact),
        Some(Command::Dream) => Ok(Handled::Dream),
        // A bare `/memorize` is a usage error rather than a silent pass: without a
        // task the command would be `/dream` under another name.
        Some(Command::Memorize(task)) => {
            if task.trim().is_empty() {
                println!(
                    "Usage: /memorize <task> — for example /memorize \"the bwrap sandbox fix\"."
                );
                Ok(Handled::Done)
            } else {
                Ok(Handled::Memorize(task))
            }
        }
        Some(Command::Clear) => Ok(Handled::Clear),
        Some(Command::Memory(action)) => Ok(Handled::Memory(action)),
        Some(Command::Rewind) => {
            println!("Rewind is available in the TUI (/rewind).");
            Ok(Handled::Done)
        }
        Some(Command::Init) => Ok(Handled::Init),
        Some(Command::Doctor) => Ok(Handled::Doctor),
        Some(Command::Workflow(action)) => match action.report(&cx.workflows, cx.history) {
            WorkflowReport::Info(text) | WorkflowReport::Error(text) => {
                println!("{text}");
                Ok(Handled::Done)
            }
            WorkflowReport::Draft { name, draft } => Ok(Handled::WorkflowDraft { name, draft }),
            WorkflowReport::Edit(workflow) => Ok(Handled::WorkflowEdit(workflow)),
            WorkflowReport::Remove(name) => Ok(Handled::WorkflowRemove(name)),
            WorkflowReport::Invoke(invocation) => Ok(Handled::WorkflowInvoke(invocation)),
        },
        Some(Command::Embed(action)) => Ok(Handled::Embed(action)),
        Some(Command::Export(request)) => Ok(Handled::Export(request)),
        Some(Command::Import(path)) => {
            if path.as_os_str().is_empty() {
                println!(
                    "Usage: /import <path> — load a transcript written by /export into a new session."
                );
                Ok(Handled::Done)
            } else {
                Ok(Handled::Import(path))
            }
        }
        Some(Command::Stream(arg)) => {
            cx.toggle_stream(arg)?;
            Ok(Handled::Done)
        }
        Some(Command::Effort(level)) => {
            if level.is_empty() {
                println!(
                    "Effort: {} (thinking {}).",
                    cx.options.effort.map_or_else(
                        || "provider default".to_string(),
                        |effort| effort.to_string()
                    ),
                    if cx.options.thinking { "ON" } else { "OFF" }
                );
                return Ok(Handled::Done);
            }
            let mut options = cx.options.clone();
            options.set_effort(&level).map_err(anyhow::Error::msg)?;
            let supported = chat::supported_efforts(
                Dialect::parse(&cx.session.dialect),
                &cx.session.provider,
                &cx.session.base_url,
                &cx.session.model,
                options.reasoning_adapter,
            );
            if let Some(level) = options.effort
                && options.thinking
                && !supported.contains(&level)
            {
                anyhow::bail!(
                    "effort '{}' is not configured for provider '{}' model '{}'; choose from {} or use the TUI effort picker",
                    level,
                    cx.session.provider,
                    cx.session.model,
                    supported
                        .iter()
                        .map(|item| item.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            cx.store
                .update_options(&cx.session.id, &options.to_json())?;
            *cx.options = options;
            let note = chat::effective_effort_note(
                Dialect::parse(&cx.session.dialect),
                &cx.session.provider,
                &cx.session.base_url,
                &cx.session.model,
                cx.options.reasoning_adapter,
                cx.options,
            );
            println!(
                "{}",
                effort_confirmation(
                    &level.to_ascii_lowercase(),
                    cx.options.thinking,
                    note.as_deref()
                )
            );
            Ok(Handled::Done)
        }
        Some(Command::Thinking(arg)) => {
            cx.toggle_thinking(arg)?;
            Ok(Handled::Done)
        }
        Some(Command::History) => {
            print_history(cx.history);
            Ok(Handled::Done)
        }
        Some(Command::Sessions) => {
            println!(
                "Session switching is available in the TUI via /sessions; use --list and --resume here."
            );
            Ok(Handled::Done)
        }
        Some(Command::Skill(subcommand)) => {
            let project = SkillStore::for_project(&cx.session.cwd);
            match subcommand.report_scoped(&project, &cx.skills) {
                SkillReport::Info(text) => println!("{}", text),
                SkillReport::Error(text) => println!("{}", text),
                SkillReport::Add(name) => println!(
                    "Skill creation is available in the interactive REPL/TUI: /skill add <name> (then choose project or global). Name: {}",
                    name
                ),
                SkillReport::Edit(name, scope) => {
                    let selected = if scope == SkillScope::Project {
                        &project
                    } else {
                        &cx.skills
                    };
                    match selected.edit(&name) {
                        Ok(path) => println!("Edited {}.", path.display()),
                        Err(error) => println!("Could not edit skill '{}': {:#}", name, error),
                    }
                }
                SkillReport::Remove(name, scope) => {
                    let selected = if scope == SkillScope::Project {
                        &project
                    } else {
                        &cx.skills
                    };
                    if confirm(&format!(
                        "Remove skill '{}' ({} scope)? [y/N]: ",
                        name,
                        if scope == SkillScope::Project {
                            "project"
                        } else {
                            "global"
                        }
                    ))? {
                        match selected.remove(&name) {
                            Ok(true) => println!("Skill '{}' removed.", name),
                            Ok(false) => println!("Skill '{}' not found.", name),
                            Err(error) => {
                                println!("Could not remove skill '{}': {:#}", name, error)
                            }
                        }
                    }
                }
                // A skill invocation is a turn, and this function has no chat
                // client: the caller runs it so the turn streams like any other.
                SkillReport::Invoke(invocation) => return Ok(Handled::SkillInvoke(invocation)),
            }
            Ok(Handled::Done)
        }
        Some(Command::Agent(agent)) => handle_agent(agent, std::path::Path::new(&cx.session.cwd)),
        Some(Command::Mcp(action)) => Ok(Handled::Mcp(action)),
        Some(Command::Schedule(action)) => Ok(Handled::Schedule(action)),
        Some(Command::Cost(action)) => Ok(Handled::Cost(action)),
        Some(Command::Admin(action)) => Ok(Handled::Admin(action)),
        Some(Command::New) => {
            println!("Starting a new conversation session.");
            Ok(Handled::New)
        }
        Some(Command::Help) => {
            println!("{}", help_text());
            Ok(Handled::Done)
        }
        Some(Command::Provider) => Ok(Handled::Provider),
        Some(Command::Models) => Ok(Handled::Models),
        Some(Command::Review(path)) => Ok(Handled::Review(path)),
        Some(Command::Decide(n)) => Ok(Handled::Decide(n)),
        Some(Command::Loop(request)) => {
            if request.task.trim().is_empty() {
                println!(
                    "Usage: /loop [<iterations>] <task> (iterations default {}, max {})",
                    DEFAULT_LOOP_ITERATIONS, MAX_LOOP_ITERATIONS
                );
                Ok(Handled::Done)
            } else {
                Ok(Handled::Loop(request))
            }
        }
        Some(Command::Unknown(name)) => {
            println!("Unknown command '{}'. Try /help.", name);
            Ok(Handled::Done)
        }
        // `is_command` gates this, so `None` only happens for empty input.
        None => Ok(Handled::Done),
    }
}

/// Handles an `/agents` subcommand. Returns `Handled::AgentActivated(name)` when
/// the caller should apply the agent to the current session.
fn handle_agent(subcommand: AgentSubcommand, project_root: &std::path::Path) -> Result<Handled> {
    if let Some(name) = agent_name(&subcommand)
        && let Err(error) = agents::validate_name(name)
    {
        println!("Invalid agent name '{}': {}", name, error);
        return Ok(Handled::Done);
    }

    let global_store = AgentStore::open()?;
    let project_store = AgentStore::for_project(project_root);
    let resolved_store = |name: &str| -> Result<Option<(AgentStore, agents::Agent)>> {
        if let Some(agent) = project_store.get(name)? {
            Ok(Some((project_store.clone(), agent)))
        } else {
            Ok(global_store
                .get(name)?
                .map(|agent| (global_store.clone(), agent)))
        }
    };
    match subcommand {
        AgentSubcommand::List => {
            let mut agents = global_store.list()?;
            let project_agents = project_store.list()?;
            for project_agent in project_agents {
                agents.retain(|agent| agent.name != project_agent.name);
                agents.push(project_agent);
            }
            agents.sort_by(|a, b| a.name.cmp(&b.name));
            if agents.is_empty() {
                println!("No agents found. Create one with /agents add <name>.");
            } else {
                println!("Agents (project definitions shadow global):");
                for agent in &agents {
                    let model = agent.model.as_deref().unwrap_or("-");
                    let provider = agent.provider.as_deref().unwrap_or("-");
                    let scope = if project_store.get(&agent.name)?.is_some() {
                        "project"
                    } else {
                        "global"
                    };
                    println!(
                        "  {} [{}] — {} (model: {}, provider: {})",
                        agent.name, scope, agent.description, model, provider
                    );
                }
            }
            Ok(Handled::Done)
        }
        AgentSubcommand::Show(name) => {
            match resolved_store(&name)? {
                Some((_store, agent)) => {
                    println!("\n=== Agent: {} ===", agent.name);
                    println!("Description: {}", agent.description);
                    println!("System prompt:\n{}", agent.system_prompt);
                    println!(
                        "Model: {}",
                        agent.model.as_deref().unwrap_or("<keep current>")
                    );
                    println!(
                        "Provider: {}",
                        agent.provider.as_deref().unwrap_or("<keep current>")
                    );
                    println!("Created: {}", agent.created_at);
                    println!("Updated: {}", agent.updated_at);
                }
                None => {
                    println!("Agent '{}' not found.", name);
                }
            }
            Ok(Handled::Done)
        }
        AgentSubcommand::Add(name) => Ok(Handled::AgentAdd(name)),
        AgentSubcommand::Remove(name) => {
            let store = if project_store.get(&name)?.is_some() {
                &project_store
            } else {
                &global_store
            };
            match store.delete(&name) {
                Ok(true) => println!("Agent '{}' deleted.", name),
                Ok(false) => println!("Agent '{}' not found.", name),
                Err(error) => println!("Could not delete agent '{}': {}", name, error),
            }
            Ok(Handled::Done)
        }
        AgentSubcommand::Edit(name) => match resolved_store(&name)? {
            Some(_) => Ok(Handled::AgentEdit(name)),
            None => {
                println!("Agent '{}' not found.", name);
                Ok(Handled::Done)
            }
        },
        AgentSubcommand::Activate(name) => match resolved_store(&name)? {
            Some(_) => Ok(Handled::AgentActivated(name)),
            None => {
                println!("Agent '{}' not found.", name);
                Ok(Handled::Done)
            }
        },
        AgentSubcommand::Unknown(usage) => {
            println!("Unknown agent command '{}'. Try /help.", usage);
            Ok(Handled::Done)
        }
    }
}

/// Returns the name carried by a subcommand that targets one agent.
fn agent_name(subcommand: &AgentSubcommand) -> Option<&str> {
    match subcommand {
        AgentSubcommand::Activate(name)
        | AgentSubcommand::Add(name)
        | AgentSubcommand::Remove(name)
        | AgentSubcommand::Show(name)
        | AgentSubcommand::Edit(name) => Some(name),
        AgentSubcommand::List | AgentSubcommand::Unknown(_) => None,
    }
}

#[cfg(test)]
#[path = "../test/commands/mod.rs"]
mod tests;
