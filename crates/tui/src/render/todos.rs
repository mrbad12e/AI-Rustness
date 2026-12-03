//! TODO panel: the model's plan, opened with `Ctrl-K`.
//!
//! One row per item with a completion box and the handle `todo_list` prints, so
//! the same ids can be pasted back into `todo_toggle`. A progress bar heads the
//! list: watching a long task advance is the point of the panel, and a "3/8"
//! count answers "how much is left" faster than counting boxes.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::App;
use crate::markdown::Style;

use super::panel::draw_panel;

/// Width of the progress bar drawn beside the count.
const BAR_WIDTH: usize = 20;

pub(super) fn draw_todos(out: &mut impl Write, app: &App, width: usize, bottom_row: usize) -> io::Result<()> {
    let todos = app.todos();
    let rows: Vec<String> = todos
        .items
        .iter()
        .map(|item| {
            let box_char = if item.completed { '☑' } else { '☐' };
            format!("{} {}  {}", box_char, item.id, item.title)
        })
        .collect();

    let title = match todos.done_of() {
        Some((completed, total)) => format!(" TODOs {completed}/{total} "),
        None => " TODOs ".to_string(),
    };

    // The progress line is a pseudo-row: `draw_panel` only highlights a row when
    // one is selected, and `usize::MAX` selects nothing, so the header never
    // looks clickable.
    let mut all_rows = Vec::with_capacity(rows.len() + 1);
    all_rows.push(progress_row(todos.completed, todos.total));
    all_rows.extend(rows);

    draw_panel(
        out,
        &title,
        &all_rows,
        usize::MAX,
        "No TODOs. The model adds them with todo_add.",
        width,
        bottom_row,
    )
}

/// `[#####-----] 5/10 (50%)`, sized to fit a panel row.
fn progress_row(completed: usize, total: usize) -> String {
    if total == 0 {
        return String::new();
    }
    let ratio = completed as f64 / total as f64;
    let filled = ((ratio * BAR_WIDTH as f64).round() as usize).min(BAR_WIDTH);
    let percent = (ratio * 100.0).round() as usize;
    format!(
        "[{}{}] {}/{} ({}%)",
        "#".repeat(filled),
        "-".repeat(BAR_WIDTH - filled),
        completed,
        total,
        percent
    )
}

/// The status-line gauge: `todos 3/8` in the same dim style as the mode flags,
/// green once everything is done.
pub(super) fn todos_status(app: &App) -> Option<(String, Style)> {
    let todos = app.todos();
    let (completed, total) = todos.done_of()?;
    let style = if completed == total {
        Style {
            fg: Some(Color::Green),
            ..Style::default()
        }
    } else {
        Style {
            fg: Some(Color::DarkGrey),
            ..Style::default()
        }
    };
    Some((format!("todos {completed}/{total}"), style))
}

#[cfg(test)]
mod todo_panel_tests {
    use super::*;
    use crate::render::wrap::text_width;

    #[test]
    fn progress_row_shows_count_and_percent() {
        assert_eq!(progress_row(0, 4), "[--------------------] 0/4 (0%)");
        assert_eq!(progress_row(2, 4), "[##########----------] 2/4 (50%)");
        assert_eq!(progress_row(4, 4), "[####################] 4/4 (100%)");
    }

    #[test]
    fn progress_row_is_blank_for_an_empty_list() {
        assert_eq!(progress_row(0, 0), "");
    }

    #[test]
    fn progress_row_never_overflows_the_bar() {
        // More completed than total (stale snapshot) must not panic or widen.
        let row = progress_row(9, 4);
        assert_eq!(text_width(&row), text_width(&progress_row(4, 4)));
        assert!(row.contains("(225%)"), "{row}");
    }
}