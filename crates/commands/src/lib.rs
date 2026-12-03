//! Slash commands available inside the chat REPL, plus the human-readable
//! transcript summary shared with `--resume`.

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
        description: "initialize project instructions (not implemented yet)",
    },
    CommandSpec {
        name: "/skill",
        arguments: "<skill-name>",
        description: "read a skill from ~/.agents/skills/<skill-name>/SKILL.md",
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
];

pub fn help_text() -> String {
    let rows: Vec<String> = COMMANDS
        .iter()
        .map(|spec| {
            let usage = if spec.arguments.is_empty() {
                spec.name.to_string()
            } else {
                format!("{} {}", spec.name, spec.arguments)
            };
            format!("{} ({})", usage, spec.description)
        })
        .collect();
    format!("Commands: {}", rows.join(", "))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToggleArg {
    Toggle,
    On,
    Off,
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Compact,
    Rewind,
    Init,
    Stream(ToggleArg),
    History,
    Sessions,
    Skill(String),
    New,
    Help,
    Unknown(String),
}

/// Commands are parsed and partly executed here, but `/compact` needs a model
/// request, so the caller runs it with its own client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handled {
    Done,
    Compact,
    New,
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
            other => Command::Unknown(other.to_string()),
        };
        Some(command)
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
        Some(Command::Init) => {
            println!("/init is not implemented yet.");
            Ok(Handled::Done)
        }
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
        Some(Command::New) => {
            println!("Starting a new conversation session.");
            Ok(Handled::New)
        }
        Some(Command::Help) => {
            println!("{}", help_text());
            Ok(Handled::Done)
        }
        Some(Command::Unknown(name)) => {
            println!("Unknown command '{}'. Try /help.", name);
            Ok(Handled::Done)
        }
        // `is_command` gates this, so `None` only happens for empty input.
        None => Ok(Handled::Done),
    }
}

#[cfg(test)]
#[path = "../test/commands.rs"]
mod tests;
