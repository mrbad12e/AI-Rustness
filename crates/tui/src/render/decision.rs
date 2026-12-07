//! The decision panel and the decision prompt.
//!
//! The pending list is an ambient pane (like the TODOs pane): it shares the
//! screen with the transcript instead of covering it. The prompt no longer
//! floats over the conversation: it docks directly above the input line, like
//! the `/`-command and `@`-mention palettes, so it reads as one unit with the
//! composer.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::{App, DecisionPrompt, DecisionRow};
use crate::markdown::{Span, Style};

use super::{draw_spans_at, draw_text_at};
use super::wrap::{clip_to_width, text_width};

/// Width of the progress bar drawn beside the pending count.
const BAR_WIDTH: usize = 20;

/// Draws the decisions pane in columns `x..x+width` and rows `top_row..=bottom_row`.
///
/// Mirrors `draw_todos_pane`: title + progress bar over the pending items, one
/// row per pending decision with its id and question. Never clears, so the
/// transcript beside it is untouched.
pub(super) fn draw_decisions_pane(
    out: &mut impl Write,
    app: &App,
    x: usize,
    width: usize,
    top_row: usize,
    bottom_row: usize,
) -> io::Result<()> {
    let decisions = app.decisions();
    if decisions.pending == 0 || width < 8 || bottom_row < top_row {
        return Ok(());
    }

    let total = decisions.pending + decisions.answered;
    let marker = '▾';
    let title = format!("{marker} Decisions {}/{}", decisions.pending, total);
    draw_text_at(
        out,
        x,
        top_row,
        width,
        Style {
            fg: Some(Color::Cyan),
            bold: true,
            ..Style::default()
        },
        &title,
    )?;

    let mut row = top_row + 1;
    if row <= bottom_row {
        let progress = progress_row(decisions.pending, total);
        let progress = if text_width(&progress) <= width {
            progress
        } else {
            progress_row_fitted(decisions.pending, total, width)
        };
        draw_text_at(
            out,
            x,
            row,
            width,
            Style::fg(Color::DarkGrey),
            &progress,
        )?;
        row += 1;
    }

    let item_rows = bottom_row.saturating_sub(row).saturating_add(1);
    if item_rows == 0 {
        return Ok(());
    }

    // Pending decisions only, newest first.
    let items: Vec<&DecisionRow> = decisions
        .items
        .iter()
        .filter(|item| item.answer.is_none() && item.answer_text.is_none())
        .collect();
    let max_start = items.len().saturating_sub(item_rows);
    let section = crate::app::PanelSection::Decisions;
    let start = app.panel_scroll(section).min(max_start);
    let has_above = start > 0;

    let mut budget = item_rows;
    if has_above {
        draw_text_at(
            out,
            x,
            row,
            width,
            Style {
                fg: Some(Color::DarkGrey),
                italic: true,
                ..Style::default()
            },
            &format!("↑ {start} more"),
        )?;
        row += 1;
        budget = budget.saturating_sub(1);
    }

    let below = items.len().saturating_sub(start) > budget;
    let content_rows = if below {
        budget.saturating_sub(1)
    } else {
        budget
    };
    let end = (start + content_rows).min(items.len());
    for item in &items[start..end] {
        // One short handle per row, then the question. Reading the id twice made
        // `aaaa1111 aaaa1111  which color?` out of every row.
        draw_text_at(
            out,
            x,
            row,
            width,
            Style::default(),
            &format!("{}  {}", item.id, item.question),
        )?;
        row += 1;
    }
    if below && content_rows < budget {
        draw_text_at(
            out,
            x,
            row,
            width,
            Style {
                fg: Some(Color::DarkGrey),
                italic: true,
                ..Style::default()
            },
            &format!("… {} more", items.len() - end),
        )?;
    }
    Ok(())
}

/// `[#####-----] 5/10 (50%)`, sized to fit a pane row.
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

/// Like [`progress_row`], but shrinks the bar so the whole row fits `width`.
fn progress_row_fitted(completed: usize, total: usize, width: usize) -> String {
    if total == 0 {
        return String::new();
    }
    let ratio = completed as f64 / total as f64;
    let percent = (ratio * 100.0).round() as usize;
    let suffix = format!(" {completed}/{total} ({percent}%)");
    let bar = width.saturating_sub(suffix.len() + 2).clamp(1, BAR_WIDTH);
    let filled = ((ratio * bar as f64).round() as usize).min(bar);
    format!("[{}{}]{}", "#".repeat(filled), "-".repeat(bar - filled), suffix)
}

/// The status-line gauge: `decisions 3/8` in the same dim style as the mode
/// flags. Drawn even when the pane is hidden, so the narrow-terminal fallback
/// still reports pending decisions. A free-text answer counts as answered.
pub(super) fn decisions_status(app: &App) -> Option<(String, Style)> {
    let decisions = app.decisions();
    let total = decisions.pending + decisions.answered;
    if total == 0 {
        return None;
    }
    let style = if decisions.pending == 0 {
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
    Some((format!("decisions {}/{}", decisions.pending, total), style))
}

/// The decision prompt, docked directly above the input line like the
/// `/`-command and `@`-mention palettes. It does not float over the
/// conversation: it reads as one unit with the composer.
///
/// `cursor` is the 0-based index into the options, extended to
/// `0..=options.len()`: the last row is the extra "type my own answer" row.
/// `menu_start_y` is the first row above the input, `status_y` the status
/// line row just above it, and `prompt_rows` the row budget (already capped
/// by `menu_capacity`).
pub(super) fn draw_decision_prompt(
    out: &mut impl Write,
    _app: &App,
    prompt: &DecisionPrompt,
    cursor: usize,
    ticks: &[usize],
    width: usize,
    menu_start_y: usize,
    prompt_rows: usize,
) -> io::Result<()> {
    let width = width.max(1);
    let question_style = Style {
        fg: Some(Color::Cyan),
        bold: true,
        ..Style::default()
    };
    let hint_style = Style::fg(Color::DarkGrey);

    // Body: question, optional context, one row per option, then the extra
    // "(N+1) type my own answer" row. Cursor may land on the extra row
    // (index == options.len()).
    let mut body: Vec<(bool, String)> = Vec::new();
    body.push((false, prompt.question.clone()));
    if !prompt.context.is_empty() {
        body.push((false, format!("context: {}", prompt.context)));
    }
    for (index, option) in prompt.options.iter().enumerate() {
        let is_cursor = index == cursor;
        if prompt.multiple {
            // Checkbox instead of a bare number: the tick state is what Enter
            // submits, so it has to be visible at a glance.
            let mark = if ticks.contains(&index) { "[x]" } else { "[ ]" };
            body.push((is_cursor, format!("{mark} {}. {}", index + 1, option)));
        } else {
            body.push((is_cursor, format!("{}. {}", index + 1, option)));
        }
    }
    // Only a single-select prompt has the extra "type my own answer" row: on a
    // multiple prompt Enter submits the ticks and a typed answer needs no row.
    if !prompt.multiple {
        let extra_index = prompt.options.len();
        let on_extra = cursor == extra_index;
        body.push((
            on_extra,
            format!("{}. type my own answer", extra_index + 1),
        ));
    }

    let mut row = menu_start_y;
    let mut drawn = 0usize;
    // Reserve the last row of the budget for the hint, so the question +
    // context + options + extra row always fit within `prompt_rows`.
    let body_budget = prompt_rows.saturating_sub(1);
    for (is_cursor, text) in &body {
        if drawn >= body_budget {
            break;
        }
        let marker = if *is_cursor { "▸ " } else { "  " };
        let style = if *is_cursor {
            Style {
                bg: Some(Color::DarkGrey),
                bold: true,
                ..Style::default()
            }
        } else if drawn == 0 {
            // The question row leads the block.
            question_style
        } else {
            Style::default()
        };
        let content = clip_to_width(&format!("{}{}", marker, text), width);
        draw_spans_at(out, 0, row, width, &[Span::new(content, style)])?;
        row += 1;
        drawn += 1;
    }

    // Hint row: how to answer, and what `Space` means. The tick key is live
    // only while the input line is empty (see `handle_key`), so the hint says
    // so instead of promising a key that is text as soon as you type.
    let hint = if prompt.multiple {
        "[↑/↓] move  [Space] tick (empty line)  [Enter] submit  ·  or type your own answer (replaces the ticks)"
    } else {
        "[↑/↓] move  [Enter] select  ·  ↑/↓ to \"type my own answer\" then type"
    };
    let hint = clip_to_width(hint, width);
    let hint_row = menu_start_y + body_budget;
    if hint_row < menu_start_y + prompt_rows {
        draw_spans_at(out, 0, hint_row, width, &[Span::new(hint, hint_style)])?;
    }

    Ok(())
}

/// Whether the decision modal should be drawn on top of everything else, and
/// the cursor to render it with.
pub(super) fn decision_modal(app: &App) -> Option<(&DecisionPrompt, usize)> {
    let prompt = app.decision_prompt()?;
    let cursor = app.decision_cursor();
    Some((prompt, cursor))
}
