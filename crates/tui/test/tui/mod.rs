//! Unit tests for the `tui` crate. These never touch a real terminal.

use super::*;
use crate::app::MAX_SUBAGENT_ROWS;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL)
}

fn shift(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::SHIFT)
}

fn alt(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::ALT)
}

fn mouse(kind: MouseEventKind, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column: 0,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

/// The transcript as drawn, honoring the current tool-output toggle.
fn rendered(app: &App) -> String {
    wrapped_lines(app.entries(), 40, app.shows_tool_output())
        .0
        .iter()
        .map(RenderedLine::text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn commands_app() -> App {
    let mut app = App::new("test");
    app.set_commands(vec![
        CommandEntry {
            name: "/compact".to_string(),
            arguments: String::new(),
            description: "summarize older messages".to_string(),
        },
        CommandEntry {
            name: "/rewind".to_string(),
            arguments: String::new(),
            description: "jump back".to_string(),
        },
        CommandEntry {
            name: "/stream".to_string(),
            arguments: "[on|off]".to_string(),
            description: "toggle streaming".to_string(),
        },
        CommandEntry {
            name: "/history".to_string(),
            arguments: String::new(),
            description: "show recent turns".to_string(),
        },
        CommandEntry {
            name: "/help".to_string(),
            arguments: String::new(),
            description: "list commands".to_string(),
        },
        CommandEntry {
            name: "/agents".to_string(),
            arguments: "[<name>|add|remove|show|edit]".to_string(),
            description: "manage and switch assistant agents".to_string(),
        },
        CommandEntry {
            name: "/mouse".to_string(),
            arguments: "[on|off]".to_string(),
            description: "toggle terminal mouse capture".to_string(),
        },
    ]);
    app
}

/// An app with `/mcp` and its five verbs, the shape the binary supplies.
fn mcp_app() -> App {
    let mut app = App::new("test");
    app.set_commands(vec![CommandEntry {
        name: "/mcp".to_string(),
        arguments: "<search|inspect|add|list|remove> <name>".to_string(),
        description: "discover and install MCP servers".to_string(),
    }]);
    let verb = |name: &str, arguments: &str, description: &str| CommandEntry {
        name: name.to_string(),
        arguments: arguments.to_string(),
        description: description.to_string(),
    };
    app.set_subcommands(vec![(
        "/mcp".to_string(),
        vec![
            verb("search", "<term>", "find servers in the registry"),
            verb("inspect", "<name>", "show a server's details"),
            verb("add", "<name>", "install a server"),
            verb("list", "", "show configured servers"),
            verb("remove", "<name>", "delete a manifest"),
        ],
    )]);
    app
}

/// Fills name, description, model and provider, leaving the form at Generate
/// so a test can simulate the AI response.
fn drive_form_to_generate(app: &mut App, name: &str) {
    app.set_input(name);
    app.handle_key(key(KeyCode::Enter)); // name -> description
    app.set_input("desc");
    app.handle_key(key(KeyCode::Enter)); // description -> model
    app.set_input("");
    app.handle_key(key(KeyCode::Enter)); // model (blank) -> provider
    app.set_input("");
    app.handle_key(key(KeyCode::Enter)); // provider (blank) -> generate
}

fn mentions_app() -> App {
    let mut app = App::new("test");
    app.set_mentions(vec![
        MentionSuggestion::agent("reviewer", "reviews code"),
        MentionSuggestion::file("src/main.rs"),
        MentionSuggestion::directory("src/"),
        MentionSuggestion::file("notes file.md"),
    ]);
    app
}

/// A snapshot shaped like the JSON `todo` emits.
fn todos_json(items: &[(&str, &str, bool)]) -> String {
    let rows: Vec<String> = items
        .iter()
        .map(|(id, title, completed)| {
            format!(
                r#"{{"id":"{}","title":"{}","completed":{}}}"#,
                id, title, completed
            )
        })
        .collect();
    let completed = items.iter().filter(|(_, _, done)| *done).count();
    format!(
        r#"{{"items":[{}],"total":{},"active":{},"completed":{}}}"#,
        rows.join(","),
        items.len(),
        items.len() - completed,
        completed
    )
}

fn todos(items: &[(&str, &str, bool)]) -> Todos {
    Todos::from_json(&todos_json(items)).expect("snapshot parses")
}

fn decisions(items: &[(&str, &str, &str, bool)]) -> Decisions {
    let rows: Vec<DecisionRow> = items
        .iter()
        .map(|(id, question, context, answered)| DecisionRow {
            id: id.to_string(),
            question: question.to_string(),
            options: vec!["yes".to_string(), "no".to_string()],
            context: context.to_string(),
            // A free-text answer counts as answered, exactly as the pane counts it.
            answer_text: if *answered { Some(String::new()) } else { None },
            answer: None,
            owner: String::new(),
            owner_label: String::new(),
        })
        .collect();
    Decisions {
        items: rows,
        pending: items.iter().filter(|(_, _, _, answered)| !*answered).count(),
        answered: items.iter().filter(|(_, _, _, answered)| *answered).count(),
        main_owner: None,
    }
}

fn subagent_row(
    id: &str,
    agent: &str,
    status: SubagentStatus,
    steps: usize,
    last: &str,
) -> SubagentRow {
    SubagentRow {
        id: id.to_string(),
        agent: agent.to_string(),
        provider: "test".to_string(),
        model: "model-b".to_string(),
        task: "t".to_string(),
        status,
        steps,
        last: last.to_string(),
    }
}

/// Draws the full screen and returns the raw string for inspecting cell
/// positions. `width`/`height` are the terminal size.
fn draw_screen(app: &mut App, width: u16, height: u16) -> String {
    let mut buffer = Vec::new();
    draw(&mut buffer, app, width, height).unwrap();
    String::from_utf8_lossy(&buffer).to_string()
}


mod terminal_modes;
mod commands_palette;
mod input;
mod interaction;
mod transcript;
mod streaming;
mod tool_calls;
mod pickers;
mod agent_form;
mod mentions;
mod todos;
mod decision_prompt;
mod decision_rendering;
mod permission_rendering;
mod admin_prompt;
mod frame;
mod attribution;
mod subagents;
mod column_layout;
mod split_layout;
