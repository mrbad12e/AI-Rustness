//! Slash commands available inside the chat REPL, plus the human-readable
//! transcript summary shared with `--resume`.

use anyhow::Result;
use chat::{ChatMessage, SessionOptions};
use store::{Session, Store};

const HISTORY_LIMIT: usize = 20;
const HISTORY_TEXT_LIMIT: usize = 400;

pub const HELP: &str =
    "Commands: /thinking [on|off] (toggle extended thinking), /history (show recent turns), exit";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThinkingArg {
    Toggle,
    On,
    Off,
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Thinking(ThinkingArg),
    History,
    Help,
    Unknown(String),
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
            "/thinking" => Command::Thinking(match parts.next() {
                None => ThinkingArg::Toggle,
                Some("on" | "true" | "1") => ThinkingArg::On,
                Some("off" | "false" | "0") => ThinkingArg::Off,
                Some(other) => ThinkingArg::Invalid(other.to_string()),
            }),
            "/history" => Command::History,
            "/help" => Command::Help,
            other => Command::Unknown(other.to_string()),
        };
        Some(command)
    }
}

pub fn is_command(input: &str) -> bool {
    input.starts_with('/')
}

pub fn is_exit(input: &str) -> bool {
    input.eq_ignore_ascii_case("exit") || input.eq_ignore_ascii_case("/exit")
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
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
) -> Result<()> {
    match Command::parse(input) {
        Some(Command::Thinking(ThinkingArg::Toggle)) => {
            let desired = !options.thinking;
            set_thinking(desired, options, store, session)
        }
        Some(Command::Thinking(ThinkingArg::On)) => {
            set_thinking(true, options, store, session)
        }
        Some(Command::Thinking(ThinkingArg::Off)) => {
            set_thinking(false, options, store, session)
        }
        Some(Command::Thinking(ThinkingArg::Invalid(value))) => {
            println!("Unknown value '{}'. Usage: /thinking [on|off]", value);
            Ok(())
        }
        Some(Command::History) => {
            print_history(history);
            Ok(())
        }
        Some(Command::Help) => {
            println!("{}", HELP);
            Ok(())
        }
        Some(Command::Unknown(name)) => {
            println!("Unknown command '{}'. Try /help.", name);
            Ok(())
        }
        // `is_command` gates this, so `None` only happens for empty input.
        None => Ok(()),
    }
}

#[cfg(test)]
#[path = "../test/commands.rs"]
mod tests;
