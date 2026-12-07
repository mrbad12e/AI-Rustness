//! `/mcp add` in the TUI.
//!
//! The REPL reads environment values and the final `y` from stdin. The TUI owns
//! the terminal, so it reuses the chat input line for each step instead — the
//! same shape as `/provider` — and keeps the registry logic in `mcp_cmd`.

use super::*;

/// The two things the conversation waits for: a value, or a yes/no.
pub(super) enum McpFlow {
    Env(AddFlow),
    Confirm(AddFlow),
}

/// Starts `/mcp add <name>`: fetch, classify, then ask for the first required
/// variable or show the confirmation screen. `None` means the command is over
/// (refused, failed, or nothing to ask).
pub(super) async fn start_mcp_add(
    name: &str,
    scope: app::mcp_cmd::Scope,
    app: &mut App,
) -> Option<McpFlow> {
    match AddFlow::start(name, scope).await {
        Ok(flow) => advance_mcp_add(flow, app),
        Err(error) => {
            app.apply(Update::Error(format!("mcp add: {error}")));
            None
        }
    }
}

/// Renders whatever the flow is waiting for next.
fn advance_mcp_add(flow: AddFlow, app: &mut App) -> Option<McpFlow> {
    match flow.step() {
        AddStep::Env {
            name,
            format,
            description,
            secret,
        } => {
            // A secret is echoed by the input line; saying so is better than
            // silently showing a token that the user assumed was masked.
            let warning = if secret {
                " (secret — this line is echoed in clear text)"
            } else {
                ""
            };
            app.apply(Update::Info(format!(
                "MCP env {name}{warning}\n  format: {format}\n  {description}\n\
                 Type the value, or 'cancel' to abort:"
            )));
            Some(McpFlow::Env(flow))
        }
        AddStep::Confirm { screen } => {
            // The screen already ends with `Proceed? (y/N)`.
            app.apply(Update::Info(screen));
            Some(McpFlow::Confirm(flow))
        }
    }
}

/// Consumes one submitted line for the active `/mcp add` flow.
pub(super) async fn advance_mcp_add_input(
    flow: McpFlow,
    input: &str,
    app: &mut App,
) -> Option<McpFlow> {
    let text = input.trim();
    if text.eq_ignore_ascii_case("cancel") || text == "/cancel" {
        app.apply(Update::Info(
            "/mcp add cancelled — nothing was written.".to_string(),
        ));
        return None;
    }

    match flow {
        McpFlow::Env(mut add) => match add.answer(text) {
            Ok(()) => advance_mcp_add(add, app),
            Err(error) => {
                app.apply(Update::Error(error));
                Some(McpFlow::Env(add))
            }
        },
        McpFlow::Confirm(add) => {
            if text.eq_ignore_ascii_case("y") || text.eq_ignore_ascii_case("yes") {
                match add.install().await {
                    Ok(message) => app.apply(Update::Info(message)),
                    Err(error) => app.apply(Update::Error(format!("mcp add: {error}"))),
                }
            } else {
                app.apply(Update::Info(
                    "/mcp add cancelled — nothing was written.".to_string(),
                ));
            }
            None
        }
    }
}
