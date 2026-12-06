//! Slash commands available inside the chat REPL, plus the human-readable
//! transcript summary shared with `--resume`.

use std::fs;
use std::path::PathBuf;

use agents::AgentStore;
use anyhow::{Context, Result};
use chat_protocol::{ChatMessage, SessionOptions};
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
        description: "toggle extended thinking",
    },
    CommandSpec {
        name: "/mouse",
        arguments: "[on|off]",
        description: "toggle terminal mouse capture (off = drag to select and copy)",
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
        description: "create AGENTS.md with project instructions",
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
        arguments: "<skill-name>|list",
        description: "load a skill; /skill list, /skill:<name> [show|use|load|edit|remove]",
    },
    CommandSpec {
        name: "/agents",
        arguments: "[<name>|add|remove|show|edit]",
        description: "manage and switch assistant agents",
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
    Rewind,
    Init,
    Review(Option<String>),
    Loop(LoopRequest),
    Stream(ToggleArg),
    Thinking(ToggleArg),
    /// Release or re-acquire terminal mouse capture. The terminal itself owns
    /// the state, so `commands` only parses the request.
    Mouse(ToggleArg),
    History,
    Sessions,
    Skill(SkillSubcommand),
    Agent(AgentSubcommand),
    New,
    Help,
    Provider,
    Models,
    Unknown(String),
}

/// A subcommand of `/skill`. The canonical form is `/skill:<name>`, with an
/// optional trailing `show`/`edit`/`remove`. `show`, `use` and `load` are all
/// aliases of showing the skill's `SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillSubcommand {
    /// `/skill list` — every installed skill.
    List,
    /// `/skill:<name>` (or `show`/`use`/`load`) — read a skill's `SKILL.md`.
    Show(String),
    /// `/skill:<name> edit` — open it in `$EDITOR`.
    Edit(String),
    /// `/skill:<name> remove` — delete it after confirmation.
    Remove(String),
    /// `/skill:<name> <other>` — carries the requested skill name and the
    /// unrecognised trailing word so the error can name the offending verb.
    Unknown { name: String, verb: String },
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
    /// Show or prune curated memory; the caller owns the store.
    Memory(MemoryAction),
    New,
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
    /// Review code at the given path; the caller owns the HTTP client and reads
    /// the target files, then sends a review request to the model.
    Review(Option<String>),
    /// Work a task across several turns until it reports done or the cap is hit.
    /// The caller owns the HTTP client and the turn runner.
    Loop(LoopRequest),
}

impl Command {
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
            "/memory" => {
                // The body of `/memory edit` may contain spaces, so the rest of the
                // line is passed through unsplit instead of taking one word.
                let rest = input[name.len()..].trim_start();
                let (verb, tail) = match rest.split_once(char::is_whitespace) {
                    Some((verb, tail)) => (Some(verb), tail.trim_start()),
                    None if rest.is_empty() => (None, ""),
                    None => (Some(rest), ""),
                };
                Command::Memory(parse_memory_action(verb, tail))
            }
            "/rewind" => Command::Rewind,
            "/init" => Command::Init,
            "/review" => Command::Review(parts.next().map(|p| p.to_string())),
            "/loop" => Command::Loop(parse_loop(input[name.len()..].trim_start())),
            "/stream" => Command::Stream(parse_toggle(parts.next())),
            "/thinking" => Command::Thinking(parse_toggle(parts.next())),
            "/mouse" => Command::Mouse(parse_toggle(parts.next())),
            "/history" => Command::History,
            "/sessions" => Command::Sessions,
            n if n == "/skill" || n.starts_with("/skill:") => {
                Command::Skill(parse_skill(n, parts))
            }
            "/new" => Command::New,
            "/help" => Command::Help,
            "/provider" => Command::Provider,
            "/models" => Command::Models,
            "/agents" => Command::Agent(parse_agent(parts)),
            other => Command::Unknown(other.to_string()),
        };
        Some(command)
    }
}

/// Parses the `/skill` family. The name may be attached (`/skill:name`) or
/// passed as a separate word (`/skill name`), and `show`/`use`/`load`/`edit`/
/// `remove` may follow it. `show`, `use` and `load` are aliases for showing
/// the skill.
fn parse_skill(head: &str, mut parts: std::str::SplitWhitespace<'_>) -> SkillSubcommand {
    let first = parts.next();
    // `/skill:name` puts the name in the command word itself, so the first
    // separate word is then the optional verb.
    let (name, verb) = match head.strip_prefix("/skill:") {
        Some(attached) if !attached.is_empty() => (Some(attached.to_string()), first),
        _ => (first.map(str::to_string), parts.next()),
    };

    match name {
        // Bare `/skill` and `/skill list` both list installed skills.
        None => SkillSubcommand::List,
        Some(name) if name.eq_ignore_ascii_case("list") && verb.is_none() => SkillSubcommand::List,
        // Verbs are matched case-insensitively, like the `list` name above, so a
        // shouted `/skill:demo SHOW` is not an error the user has to decode.
        Some(name) => match verb {
            None => SkillSubcommand::Show(name),
            Some(verb)
                if verb.eq_ignore_ascii_case("show")
                    || verb.eq_ignore_ascii_case("use")
                    || verb.eq_ignore_ascii_case("load") =>
            {
                SkillSubcommand::Show(name)
            }
            Some(verb) if verb.eq_ignore_ascii_case("edit") => SkillSubcommand::Edit(name),
            Some(verb) if verb.eq_ignore_ascii_case("remove") => SkillSubcommand::Remove(name),
            Some(verb) => SkillSubcommand::Unknown {
                name,
                verb: verb.to_string(),
            },
        },
    }
}

/// Renders one `/skill` subcommand. `Show` and `List` are read-only, so they
/// produce text; `Edit`/`Remove` mutate the skills directory, so the caller runs
/// them (it owns the confirmation prompt and the editor process).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillReport {
    Info(String),
    Error(String),
    Edit(String),
    Remove(String),
}

/// Resolves a typed name to a single installed skill, listing candidates when
/// the name is ambiguous. Keeps long skill names from needing exact typing.
fn resolve_skill(skill: &str) -> std::result::Result<String, String> {
    let matches = match_skills(skill).map_err(|error| format!("{:#}", error))?;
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

/// Applies a `/skill` subcommand. Never prints, so the REPL and the TUI can
/// present the result their own way.
pub fn skill_report(subcommand: &SkillSubcommand) -> SkillReport {
    match subcommand {
        SkillSubcommand::List => match list_skills() {
            Ok(skills) => SkillReport::Info(skills_text(&skills)),
            Err(error) => SkillReport::Error(format!("Could not list skills: {:#}", error)),
        },
        SkillSubcommand::Show(requested) => match resolve_skill(requested) {
            Err(message) => SkillReport::Error(message),
            Ok(name) => match read_skill(&name) {
                Ok(content) => SkillReport::Info(format!("\n=== Skill: {} ===\n{}", name, content)),
                Err(error) => {
                    SkillReport::Error(format!("Could not read skill '{}': {:#}", name, error))
                }
            },
        },
        SkillSubcommand::Edit(requested) => match resolve_skill(requested) {
            Err(message) => SkillReport::Error(message),
            Ok(name) => SkillReport::Edit(name),
        },
        SkillSubcommand::Remove(requested) => match resolve_skill(requested) {
            Err(message) => SkillReport::Error(message),
            Ok(name) => SkillReport::Remove(name),
        },
        SkillSubcommand::Unknown { name, verb } => SkillReport::Error(format!(
            "Unknown /skill option '{verb}' for skill '{name}'. Usage: /skill:<name> [show|edit|remove], /skill list"
        )),
    }
}

fn parse_agent(mut parts: std::str::SplitWhitespace<'_>) -> AgentSubcommand {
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

/// Parse `/memory`'s optional argument. `Done`-style errors are avoided by
/// returning an explicit `List` for an unknown word: printing help is friendlier
/// than failing a command whose only real argument is an id.
///
/// `rest` holds everything after the subcommand verb, unsplit, because an edited
/// body contains spaces: `/memory edit abc123 the build is quiet`.
fn parse_memory_action(sub: Option<&str>, rest: &str) -> MemoryAction {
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
            Some((id, body)) if id.is_empty() => MemoryAction::EditFile(body.trim().to_string()),
            Some((id, body)) => MemoryAction::Edit(id.to_string(), body.trim().to_string()),
        },
        _ => MemoryAction::List,
    }
}

/// Parses `/loop`'s arguments. The first word is an iteration cap only when it
/// is a bare number, so a task whose first word merely contains digits ("3x
/// flaky tests ...") is still a task rather than a truncated prompt.
fn parse_loop(rest: &str) -> LoopRequest {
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
                c.is_whitespace() || matches!(c, '*' | '_' | '`' | '#' | '"' | '\'' | '.' | '!' | ':')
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

fn parse_toggle(value: Option<&str>) -> ToggleArg {
    match value {
        None => ToggleArg::Toggle,
        Some("on" | "true" | "1") => ToggleArg::On,
        Some("off" | "false" | "0") => ToggleArg::Off,
        Some(other) => ToggleArg::Invalid(other.to_string()),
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

/// Directory holding installed skills: `~/.agents/skills/`.
pub fn skill_dir() -> Result<PathBuf> {
    let home = std::env::home_dir()
        .ok_or_else(|| anyhow::anyhow!("could not determine home directory"))?;
    Ok(home.join(".agents").join("skills"))
}

/// Returns the `SKILL.md` path for a skill, rejecting names that could escape
/// the skills directory (the same rule agent names use).
pub fn skill_path(skill: &str) -> Result<PathBuf> {
    agents::validate_name(skill)
        .with_context(|| format!("invalid skill name '{}'", skill))?;
    Ok(skill_dir()?.join(skill).join("SKILL.md"))
}

/// Reads a skill's `SKILL.md`.
pub fn read_skill(skill: &str) -> Result<String> {
    let path = skill_path(skill)?;
    fs::read_to_string(&path)
        .with_context(|| format!("could not read {}", path.display()))
}

/// One installed skill: its directory name plus the `description:` from the
/// `SKILL.md` front matter (empty when absent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
}

/// Lists installed skills, sorted by name. Directories without a readable
/// `SKILL.md` are skipped so the list only shows usable skills.
pub fn list_skills() -> Result<Vec<SkillInfo>> {
    let dir = skill_dir()?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", dir.display()));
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
            description: skill_description(&content),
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
pub fn remove_skill(skill: &str) -> Result<bool> {
    let path = skill_path(skill)?;
    let dir = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("invalid skill path for '{}'", skill))?;
    if !dir.is_dir() {
        return Ok(false);
    }
    fs::remove_dir_all(dir).with_context(|| format!("could not remove {}", dir.display()))?;
    Ok(true)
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

/// Builds the command that opens a skill's `SKILL.md` in the user's editor,
/// plus the file path. The caller runs it, because the TUI must release the
/// terminal (raw mode and the alternate screen) first.
pub fn edit_skill_command(skill: &str) -> Result<(std::process::Command, PathBuf)> {
    let path = skill_path(skill)?;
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
pub fn edit_skill(skill: &str) -> Result<PathBuf> {
    let (mut command, path) = edit_skill_command(skill)?;
    let editor = editor_command();
    let status = command
        .status()
        .with_context(|| format!("could not run editor '{}'", editor))?;
    if !status.success() {
        anyhow::bail!("editor '{}' exited with {}", editor, status);
    }
    Ok(path)
}

/// Resolves a partial skill name (or a case-insensitive match) to installed
/// skill names: an exact name wins, otherwise a unique prefix/segment match is
/// accepted. This keeps a long list of long names from forcing exact typing.
pub fn match_skills(skill: &str) -> Result<Vec<String>> {
    let needle = skill.to_ascii_lowercase();
    let skills = list_skills()?;
    let names: Vec<String> = skills.into_iter().map(|skill| skill.name).collect();
    if names.iter().any(|name| name == skill) {
        return Ok(vec![skill.to_string()]);
    }
    let prefix: Vec<String> = names
        .iter()
        .filter(|name| name.to_ascii_lowercase().starts_with(&needle))
        .cloned()
        .collect();
    if !prefix.is_empty() {
        return Ok(prefix);
    }
    Ok(names
        .into_iter()
        .filter(|name| name.to_ascii_lowercase().contains(&needle))
        .collect())
}

/// Formats the `/skill list` table, showing the name and its description.
pub fn skills_text(skills: &[SkillInfo]) -> String {
    if skills.is_empty() {
        return format!(
            "No skills installed. Add one under {}.",
            skill_dir()
                .map(|dir| dir.display().to_string())
                .unwrap_or_else(|_| "~/.agents/skills".to_string())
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
/// name (`/skill:<name>`, or "follow the `review` skill") has no way to guess
/// where the file is. `None` when there are no skills or the directory cannot be
/// read, so the block is simply omitted rather than telling a child to look at
/// nothing.
///
/// This only *names* skills; loading one is still `/skill:<name>`, which is a
/// front-end command (`commands::skill_report`). A child cannot run it.
pub fn skills_hint() -> Option<String> {
    let skills = list_skills().ok()?;
    if skills.is_empty() {
        return None;
    }
    let names: Vec<&str> = skills.iter().map(|skill| skill.name.as_str()).collect();
    let dir = skill_dir().ok()?;
    Some(format!(
        "Installed skills live in `{}` as `<name>/SKILL.md`; read one with `read_file` when your \
         task names it. Installed: {}.",
        dir.display(),
        names.join(", ")
    ))
}

/// Prints prior turns so a resumed session doesn't start blind. The model always
/// receives the full transcript; this is only the human-visible summary.
pub fn print_history(history: &[ChatMessage]) {
    let visible: Vec<&ChatMessage> = history
        .iter()
        .filter(|message| message.role != "system")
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

fn set_stream(
    desired: bool,
    options: &mut SessionOptions,
    store: &mut Store,
    session: &Session,
) -> Result<()> {
    options.stream = desired;
    store.update_options(&session.id, &options.to_json())?;
    println!("Streaming mode {}.", if desired { "ON" } else { "OFF" });
    Ok(())
}

fn set_thinking(
    desired: bool,
    options: &mut SessionOptions,
    store: &mut Store,
    session: &Session,
) -> Result<()> {
    options.thinking = desired;
    store.update_options(&session.id, &options.to_json())?;
    println!("Thinking mode {}.", if desired { "ON" } else { "OFF" });
    Ok(())
}

/// Handles a slash command in place. `options` is mutated and persisted so the
/// next request and the next resume both see the change.
pub fn handle(
    input: &str,
    options: &mut SessionOptions,
    store: &mut Store,
    session: &Session,
    history: &[ChatMessage],
) -> Result<Handled> {
    match Command::parse(input) {
        Some(Command::Compact) => Ok(Handled::Compact),
        Some(Command::Dream) => Ok(Handled::Dream),
        Some(Command::Memory(action)) => Ok(Handled::Memory(action)),
        Some(Command::Rewind) => {
            println!("Rewind is available in the TUI (/rewind).");
            Ok(Handled::Done)
        }
        Some(Command::Init) => Ok(Handled::Init),
        Some(Command::Stream(ToggleArg::Toggle)) => {
            let desired = !options.stream;
            set_stream(desired, options, store, session)?;
            Ok(Handled::Done)
        }
        Some(Command::Stream(ToggleArg::On)) => {
            set_stream(true, options, store, session)?;
            Ok(Handled::Done)
        }
        Some(Command::Stream(ToggleArg::Off)) => {
            set_stream(false, options, store, session)?;
            Ok(Handled::Done)
        }
        Some(Command::Stream(ToggleArg::Invalid(value))) => {
            println!("Unknown value '{}'. Usage: /stream [on|off]", value);
            Ok(Handled::Done)
        }
        Some(Command::Thinking(ToggleArg::Toggle)) => {
            let desired = !options.thinking;
            set_thinking(desired, options, store, session)?;
            Ok(Handled::Done)
        }
        Some(Command::Thinking(ToggleArg::On)) => {
            set_thinking(true, options, store, session)?;
            Ok(Handled::Done)
        }
        Some(Command::Thinking(ToggleArg::Off)) => {
            set_thinking(false, options, store, session)?;
            Ok(Handled::Done)
        }
        Some(Command::Thinking(ToggleArg::Invalid(value))) => {
            println!("Unknown value '{}'. Usage: /thinking [on|off]", value);
            Ok(Handled::Done)
        }
        // Mouse capture is a terminal-level mode owned by the TUI; the REPL hands
        // the mouse to the terminal for its whole lifetime, so there is nothing
        // to toggle here. Saying so beats silently doing nothing.
        Some(Command::Mouse(ToggleArg::Invalid(value))) => {
            println!("Unknown value '{}'. Usage: /mouse [on|off]", value);
            Ok(Handled::Done)
        }
        Some(Command::Mouse(_)) => {
            println!("Mouse capture is only meaningful in the TUI (--tui).");
            Ok(Handled::Done)
        }
        Some(Command::History) => {
            print_history(history);
            Ok(Handled::Done)
        }
        Some(Command::Sessions) => {
            println!(
                "Session switching is available in the TUI via /sessions; use --list and --resume here."
            );
            Ok(Handled::Done)
        }
        Some(Command::Skill(subcommand)) => {
            match skill_report(&subcommand) {
                SkillReport::Info(text) => println!("{}", text),
                SkillReport::Error(text) => println!("{}", text),
                SkillReport::Edit(name) => match edit_skill(&name) {
                    Ok(path) => println!("Edited {}.", path.display()),
                    Err(error) => println!("Could not edit skill '{}': {:#}", name, error),
                },
                SkillReport::Remove(name) => {
                    if confirm(&format!("Remove skill '{}'? [y/N]: ", name))? {
                        match remove_skill(&name) {
                            Ok(true) => println!("Skill '{}' removed.", name),
                            Ok(false) => println!("Skill '{}' not found.", name),
                            Err(error) => println!("Could not remove skill '{}': {:#}", name, error),
                        }
                    } else {
                        println!("Skill '{}' kept.", name);
                    }
                }
            }
            Ok(Handled::Done)
        }
        Some(Command::Agent(agent)) => handle_agent(agent),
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
fn handle_agent(subcommand: AgentSubcommand) -> Result<Handled> {
    if let Some(name) = agent_name(&subcommand)
        && let Err(error) = agents::validate_name(name)
    {
        println!("Invalid agent name '{}': {}", name, error);
        return Ok(Handled::Done);
    }

    let agent_store = AgentStore::open()?;
    match subcommand {
        AgentSubcommand::List => {
            let agents = agent_store.list()?;
            if agents.is_empty() {
                println!("No agents found. Create one with /agents add <name>.");
            } else {
                println!("Agents:");
                for agent in &agents {
                    let model = agent.model.as_deref().unwrap_or("-");
                    let provider = agent.provider.as_deref().unwrap_or("-");
                    println!(
                        "  {} — {} (model: {}, provider: {})",
                        agent.name, agent.description, model, provider
                    );
                }
            }
            Ok(Handled::Done)
        }
        AgentSubcommand::Show(name) => {
            match agent_store.get(&name) {
                Ok(Some(agent)) => {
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
                Ok(None) => {
                    println!("Agent '{}' not found.", name);
                }
                Err(error) => {
                    println!("Could not read agent '{}': {}", name, error);
                }
            }
            Ok(Handled::Done)
        }
        AgentSubcommand::Add(name) => Ok(Handled::AgentAdd(name)),
        AgentSubcommand::Remove(name) => {
            match agent_store.delete(&name) {
                Ok(true) => println!("Agent '{}' deleted.", name),
                Ok(false) => println!("Agent '{}' not found.", name),
                Err(error) => println!("Could not delete agent '{}': {}", name, error),
            }
            Ok(Handled::Done)
        }
        AgentSubcommand::Edit(name) => match agent_store.get(&name) {
            Ok(Some(_)) => Ok(Handled::AgentEdit(name)),
            Ok(None) => {
                println!("Agent '{}' not found.", name);
                Ok(Handled::Done)
            }
            Err(error) => {
                println!("Could not read agent '{}': {}", name, error);
                Ok(Handled::Done)
            }
        },
        AgentSubcommand::Activate(name) => match agent_store.get(&name) {
            Ok(Some(_)) => Ok(Handled::AgentActivated(name)),
            Ok(None) => {
                println!("Agent '{}' not found.", name);
                Ok(Handled::Done)
            }
            Err(error) => {
                println!("Could not read agent '{}': {}", name, error);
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
#[path = "../test/commands.rs"]
mod tests;
