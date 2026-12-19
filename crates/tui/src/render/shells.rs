//! Shells panel: background shells started with `Ctrl-B`.
//!
//! One row per shell: id, state, command, and the latest output line, which is
//! what makes a long build legible without expanding the transcript.

use std::io::{self, Write};

use crate::app::App;
use shells::Shell;

use super::panel::Panel;

pub(super) fn draw_shells(
    out: &mut impl Write,
    app: &App,
    width: usize,
    bottom_row: usize,
) -> io::Result<()> {
    let shells = app.shells().shells();
    let rows: Vec<String> = shells.iter().map(shell_row).collect();

    let selected = app
        .shell_picker()
        .map(|picker| picker.selected)
        .unwrap_or(0)
        .min(rows.len().saturating_sub(1));
    let title = if rows.is_empty() {
        " Shells ".to_string()
    } else {
        format!(" Shells {}/{} ", selected + 1, rows.len())
    };

    Panel::new(
        &title,
        &rows,
        selected,
        "No background shells. Type a command, then Ctrl-B.",
        width,
        bottom_row,
    )
    .draw(out)
}

fn shell_row(shell: &Shell) -> String {
    let mut row = format!(
        "{:>2}  {:<7}  {}",
        shell.id(),
        shell.state().label(),
        shell.command()
    );
    if let Some(line) = shell.last_line().as_deref().map(str::trim)
        && !line.is_empty()
    {
        row.push_str("  ·  ");
        row.push_str(line);
    }
    row
}
