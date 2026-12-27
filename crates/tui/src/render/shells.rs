//! Combined panel for Ctrl-B user shells and model-managed background jobs.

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
    let total = shells.len() + app.managed_jobs().len();
    let rows: Vec<String> = (0..total)
        .map(|index| {
            if index < shells.len() {
                shell_row(&shells[index])
            } else {
                let job = &app.managed_jobs()[index - shells.len()];
                let detail = if job.kind == "agent" {
                    format!("agent {}", job.label)
                } else {
                    job.command.clone()
                };
                format!(
                    "model-{}  {:<5} {:<12}  {}  ·  {}",
                    job.id, job.kind, job.status, detail, job.log
                )
            }
        })
        .collect();

    let selected = app
        .shell_picker()
        .map(|picker| picker.selected)
        .unwrap_or(0)
        .min(rows.len().saturating_sub(1));
    let title = if rows.is_empty() {
        " Background jobs ".to_string()
    } else {
        format!(" Background jobs {}/{} ", selected + 1, rows.len())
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
        "user-{}  {:<12}  {}",
        shell.id(),
        shell.state().label(),
        shell.command()
    );
    if let Some(line) = shell
        .last_line()
        .as_deref()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        row.push_str("  ·  ");
        row.push_str(line);
    }
    row
}
