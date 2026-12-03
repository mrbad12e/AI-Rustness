//! Slash commands available inside the chat REPL, plus the human-readable
//! transcript summary shared with `--resume`.

use anyhow::Result;
use chat_protocol::{ChatMessage, SessionOptions};
use store::{Session, Store};

const HISTORY_LIMIT: usize = 20;
const HISTORY_TEXT_LIMIT: usize = 400;

pub const HELP: &str = "Commands: /thinking [on|off] (extended thinking), /stream [on|off] (streamed responses), /history (show recent turns), /sessions (switch sessions in the TUI), /help, exit";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToggleArg {
    Toggle,
    On,
    Off,
    Invalid(String),
}

/// Kept as an alias so existing callers/tests that name `ThinkingArg` keep working.
pub type ThinkingArg = ToggleArg;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Thinking(ToggleArg),
    Stream(ToggleArg),
    History,
    Sessions,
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
            "/thinking" => Command::Thinking(parse_toggle(parts.next())),
            "/stream" => Command::Stream(parse_toggle(parts.next())),
            "/history" => Command::History,
            "/sessions" => Command::Sessions,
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
) -> Result<()> {
    match Command::parse(input) {
        Some(Command::Thinking(ThinkingArg::Toggle)) => {
            let desired = !options.thinking;
            set_thinking(desired, options, store, session)
        }
        Some(Command::Thinking(ThinkingArg::On)) => set_thinking(true, options, store, session),
        Some(Command::Thinking(ThinkingArg::Off)) => set_thinking(false, options, store, session),
        Some(Command::Thinking(ThinkingArg::Invalid(value))) => {
            println!("Unknown value '{}'. Usage: /thinking [on|off]", value);
            Ok(())
        }
        Some(Command::Stream(ThinkingArg::Toggle)) => {
            let desired = !options.stream;
            set_stream(desired, options, store, session)
        }
        Some(Command::Stream(ThinkingArg::On)) => set_stream(true, options, store, session),
        Some(Command::Stream(ThinkingArg::Off)) => set_stream(false, options, store, session),
        Some(Command::Stream(ThinkingArg::Invalid(value))) => {
            println!("Unknown value '{}'. Usage: /stream [on|off]", value);
            Ok(())
        }
        Some(Command::History) => {
            print_history(history);
            Ok(())
        }
        Some(Command::Sessions) => {
            println!(
                "Session switching is available in the TUI (Ctrl-S or /sessions); use --list and --resume here."
            );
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
