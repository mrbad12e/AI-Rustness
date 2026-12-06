//! Permission prompt: a tool call is waiting on an `ask` rule.
//!
//! The panel is the only place an answer can be typed while it is open, so a
//! `y` cannot accidentally land in the chat input.

use std::io::{self, Write};

use crate::app::App;

use super::panel::draw_panel;

pub(super) fn draw_permission(
    out: &mut impl Write,
    app: &App,
    width: usize,
    bottom_row: usize,
) -> io::Result<()> {
    let Some(prompt) = app.permission_prompt() else {
        return Ok(());
    };
    let mut rows = vec![format!("{}: {}", prompt.tool, prompt.summary)];
    if !prompt.grant.is_empty() && prompt.grant != prompt.summary {
        rows.push(format!("allow for this session: {}", prompt.grant));
    }
    if !prompt.warning.is_empty() {
        // Wrapped by the panel, but kept on its own line so it reads as a
        // caution about the answer rather than as part of the summary.
        rows.push(format!("warning: {}", prompt.warning));
    }
    rows.push(String::new());
    rows.push(
        "[y] allow once   [a] allow for this session   [p] allow for this project   [n] deny"
            .to_string(),
    );
    draw_panel(
        out,
        " Permission required ",
        &rows,
        usize::MAX,
        "",
        width,
        bottom_row,
    )
}