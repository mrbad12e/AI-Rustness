//! Permission prompt: a tool call is waiting on an `ask` rule.
//!
//! The panel is the only place an answer can be typed while it is open, so a
//! `y` cannot accidentally land in the chat input.

use std::io::{self, Write};

use crate::app::{App, PermissionPrompt};

use super::panel::Panel;

impl PermissionPrompt {
    /// The rows of the prompt panel: the tool call, the session grant it would
    /// install, the interpreter warning, and the keys.
    fn rows(&self) -> Vec<String> {
        let mut rows = vec![format!("{}: {}", self.tool, self.summary)];
        if !self.grant.is_empty() && self.grant != self.summary {
            rows.push(format!("allow for this session: {}", self.grant));
        }
        if !self.warning.is_empty() {
            rows.push(format!("warning: {}", self.warning));
        }
        rows.push(String::new());
        rows.push(
            "[y] allow once   [a] allow for this session   [p] allow for this project   [n] deny"
                .to_string(),
        );
        rows
    }
}

pub(super) fn draw_permission(
    out: &mut impl Write,
    app: &App,
    width: usize,
    bottom_row: usize,
) -> io::Result<()> {
    let Some(prompt) = app.permission_prompt() else {
        return Ok(());
    };
    let rows = prompt.rows();
    // `usize::MAX`: the list is read-only, so nothing is highlighted.
    Panel::new(" Permission required ", &rows, usize::MAX, "", width, bottom_row).draw(out)
}