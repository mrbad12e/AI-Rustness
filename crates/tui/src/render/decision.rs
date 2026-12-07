//! The decision panel and the decision prompt modal.
//!
//! The pending list is an ambient pane (like the TODOs pane): it shares the
//! screen with the transcript instead of covering it. The prompt modal is a
//! centered box the turn is blocked on while `decision_ask` waits for an
//! answer — it interrupts the screen, like the permission panel.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::{App, DecisionPrompt, DecisionRow};
use crate::markdown::{Span, Style};

use super::{draw_spans_at, draw_text_at};
use super::wrap::{clip_to_width, spans_width, text_width};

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
        .filter(|item| item.answer.is_none())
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
/// still reports pending decisions.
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

/// The decision prompt modal: a centered box over the transcript. The turn is
/// blocked here until `decision_ask` gets an answer.
///
/// `cursor` is the 0-based index of the highlighted option. `bottom_row` is
/// the last row the box may occupy (the status line sits just above it).
pub(super) fn draw_decision(
    out: &mut impl Write,
    prompt: &DecisionPrompt,
    cursor: usize,
    width: usize,
    bottom_row: usize,
) -> io::Result<()> {
    let panel_width = width.min(88);
    let inner = panel_width.saturating_sub(4);
    if panel_width < 10 || bottom_row < 3 {
        return Ok(());
    }

    let margin = " ".repeat(width.saturating_sub(panel_width) / 2);
    let border = Style::fg(Color::DarkGrey);
    let title_style = Style {
        fg: Some(Color::Cyan),
        bold: true,
        ..Style::default()
    };

    // Body rows: question, optional context, blank, then one entry per option.
    //
    // These are typed as `BodyRow` rather than sniffed out of the rendered
    // string: an earlier version decided "is this an option?" by checking
    // whether the text before the first `.` parsed as a number, which
    // mis-highlighted a question whose first words happen to be numeric
    // ("2024 revenue?").
    enum BodyRow {
        Plain(String),
        Option(usize, String),
    }

    let mut body: Vec<BodyRow> = Vec::new();
    body.push(BodyRow::Plain(prompt.question.clone()));
    if !prompt.context.is_empty() {
        body.push(BodyRow::Plain(format!("context: {}", prompt.context)));
    }
    body.push(BodyRow::Plain(String::new()));
    for (index, option) in prompt.options.iter().enumerate() {
        body.push(BodyRow::Option(index, format!("{}. {}", index + 1, option)));
    }

    let panel_height = body.len() + 4; // top border + body + bottom border + footer
    let top = 1 + bottom_row.saturating_sub(panel_height) / 2;
    let left = width.saturating_sub(panel_width) / 2;

    // Top border with title.
    let title = clip_to_width(" Decision required ", panel_width.saturating_sub(4));
    let title_width = text_width(&title);
    let mut spans: Vec<Span> = vec![Span::new(margin.clone(), Style::default())];
    spans.push(Span::new("┌".to_string(), border));
    spans.push(Span::new(title, title_style));
    let fill = panel_width.saturating_sub(2 + title_width);
    spans.push(Span::new("─".repeat(fill), border));
    spans.push(Span::new("┐".to_string(), border));
    draw_spans_at(out, left, top, panel_width, &spans)?;

    // Body rows.
    for (offset, row) in body.iter().enumerate() {
        let (cursor_row, row_text) = match row {
            BodyRow::Plain(text) => (false, text.as_str()),
            BodyRow::Option(index, text) => (*index == cursor, text.as_str()),
        };
        let marker = if cursor_row { "▸ " } else { "  " };
        let style = if cursor_row {
            Style {
                bg: Some(Color::DarkGrey),
                bold: true,
                ..Style::default()
            }
        } else {
            Style::default()
        };
        let content = clip_to_width(&format!("{}{}", marker, row_text), inner);
        let mut row_spans: Vec<Span> = vec![
            Span::new(margin.clone(), Style::default()),
            Span::new("│".to_string(), border),
            Span::new(" ".to_string(), Style::default()),
            Span::new(content, style),
        ];
        let used = spans_width(&row_spans);
        if used < panel_width - 2 {
            row_spans.push(Span::new(" ".repeat(panel_width - 2 - used), Style::default()));
        }
        row_spans.push(Span::new(" ".to_string(), Style::default()));
        row_spans.push(Span::new("│".to_string(), border));
        draw_spans_at(out, left, top + 1 + offset, panel_width, &row_spans)?;
    }

    // Bottom border.
    let mut bottom_spans: Vec<Span> = vec![Span::new(margin.clone(), Style::default())];
    bottom_spans.push(Span::new("└".to_string(), border));
    bottom_spans.push(Span::new("─".repeat(panel_width.saturating_sub(2)), border));
    bottom_spans.push(Span::new("┘".to_string(), border));
    draw_spans_at(out, left, top + 1 + body.len(), panel_width, &bottom_spans)?;

    // Footer hint line just under the box.
    let footer =
        "[1-9] pick   [j/k] move   [Enter] submit   or type your own answer";
    let footer = clip_to_width(footer, inner);
    let mut hint_spans: Vec<Span> = vec![Span::new(margin, Style::default())];
    hint_spans.push(Span::new(footer, Style::fg(Color::DarkGrey)));
    draw_spans_at(out, left, top + 2 + body.len(), panel_width, &hint_spans)?;

    Ok(())
}

/// Whether the decision modal should be drawn on top of everything else, and
/// the cursor to render it with.
pub(super) fn decision_modal(app: &App) -> Option<(&DecisionPrompt, usize)> {
    let prompt = app.decision_prompt()?;
    let cursor = app.decision_cursor();
    Some((prompt, cursor))
}
