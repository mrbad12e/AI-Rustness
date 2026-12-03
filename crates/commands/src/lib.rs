//! Slash commands available inside the chat REPL, plus the human-readable
//! transcript summary shared with `--resume`.

use agents::AgentStore;
use anyhow::Result;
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
        name: "/skill",
        arguments: "<skill-name>",
        description: "read a skill from ~/.agents/skills/<skill-name>/SKILL.md",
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Compact,
    Rewind,
    Init,
    Review(Option<String>),
    Stream(ToggleArg),
    History,
    Sessions,
    Skill(String),
    Agent(AgentSubcommand),
    New,
    Help,
    Provider,
    Models,
    Unknown(String),
}

/// Commands are parsed and partly executed here, but `/compact` needs a model
/// request, so the caller runs it with its own client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handled {
    Done,
    Compact,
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
            "/rewind" => Command::Rewind,
            "/init" => Command::Init,
            "/review" => Command::Review(parts.next().map(|p| p.to_string())),
            "/stream" => Command::Stream(parse_toggle(parts.next())),
            "/history" => Command::History,
            "/sessions" => Command::Sessions,
            n if n.starts_with("/skill") => {
                // Support both `/skill <name>` and `/skill:<name>`
                let skill = parts
                    .next()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| n.strip_prefix("/skill:").unwrap_or("").to_string());
                Command::Skill(skill)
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

/// Reads a skill's `SKILL.md` from `~/.agents/skills/<skill-name>/SKILL.md`.
pub fn read_skill(skill: &str) -> Result<String> {
    let home = std::env::home_dir()
        .ok_or_else(|| anyhow::anyhow!("could not determine home directory"))?;
    let path = home.join(".agents").join("skills").join(skill).join("SKILL.md");
    std::fs::read_to_string(&path).map_err(|e| {
        anyhow::anyhow!(
            "could not read {}: {}",
            path.display(),
            e
        )
    })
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
        Some(Command::History) => {
            print_history(history);
            Ok(Handled::Done)
        }
        Some(Command::Sessions) => {
            println!(
                "Session switching is available in the TUI (Ctrl-S or /sessions); use --list and --resume here."
            );
            Ok(Handled::Done)
        }
        Some(Command::Skill(name)) => {
            if name.is_empty() {
                println!("Usage: /skill:<skill-name> or /skill <skill-name>");
            } else {
                match read_skill(&name) {
                    Ok(content) => {
                        println!("\n=== Skill: {} ===\n{}", name, content);
                    }
                    Err(error) => {
                        println!("Could not read skill '{}': {}", name, error);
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
