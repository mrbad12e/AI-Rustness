//! The decision panel and the decision prompt.
//!
//! The pending list is an ambient pane (like the TODOs pane): it shares the
//! screen with the transcript instead of covering it. The prompt docks directly
//! above the input line, like the `/`-command and `@`-mention palettes, so it
//! reads as one unit with the composer.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::{App, DecisionPrompt, Decisions};
use crate::markdown::{Span, Style};

use super::draw_spans_at;
use super::draw_text_at;
use super::progress::ProgressBar;
use super::wrap::clip_to_width;

impl Decisions {
    /// The rows of the pane body: the pending questions, newest first.
    fn pending(&self) -> Vec<&crate::app::DecisionRow> {
        self.items
            .iter()
            .filter(|item| item.answer.is_none() && item.answer_text.is_none())
            .collect()
    }

    /// Pending plus answered, which is the whole list.
    fn total(&self) -> usize {
        self.pending + self.answered
    }

    /// The title row: `▾ Decisions 2/5`.
    fn title(&self) -> String {
        format!("▾ Decisions {}/{}", self.pending().len(), self.total())
    }

    /// The status-line gauge; a free-text answer counts as answered.
    pub(super) fn status(&self) -> Option<(String, Style)> {
        let total = self.total();
        if total == 0 {
            return None;
        }
        let style = if self.pending == 0 {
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
        Some((
            format!("decisions {}/{}", self.pending().len(), total),
            style,
        ))
    }
}

/// Draws the decisions pane in columns `x..x+width` and rows `top_row..=bottom_row`.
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
        &decisions.title(),
    )?;

    let mut row = top_row + 1;
    if row <= bottom_row {
        draw_text_at(
            out,
            x,
            row,
            width,
            Style::fg(Color::DarkGrey),
            &ProgressBar::new(decisions.pending().len(), decisions.total()).row(width),
        )?;
        row += 1;
    }

    let item_rows = bottom_row.saturating_sub(row).saturating_add(1);
    if item_rows == 0 {
        return Ok(());
    }

    let items = decisions.pending();
    let max_start = items.len().saturating_sub(item_rows);
    let section = crate::app::PanelSection::Decisions;
    let start = app.panel_scroll(section).min(max_start);

    let hint_style = Style {
        fg: Some(Color::DarkGrey),
        italic: true,
        ..Style::default()
    };
    let mut budget = item_rows;
    if start > 0 {
        draw_text_at(out, x, row, width, hint_style, &format!("↑ {start} more"))?;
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
            hint_style,
            &format!("… {} more", items.len() - end),
        )?;
    }
    Ok(())
}

/// The status-line gauge for the decision list.
pub(super) fn decisions_status(app: &App) -> Option<(String, Style)> {
    app.decisions().status()
}

impl DecisionPrompt {
    /// The prompt's rows: question, context, options, and the extra
    /// "type my own answer" row a single-select prompt has.
    fn body(&self, cursor: usize, ticks: &[usize]) -> Vec<(bool, String)> {
        let mut body = vec![(false, self.question.clone())];
        if !self.context.is_empty() {
            body.push((false, format!("context: {}", self.context)));
        }
        for (index, option) in self.options.iter().enumerate() {
            let is_cursor = index == cursor;
            // A checkbox instead of a bare number on a `multiple_ask`: the tick
            // state is what Enter submits, so it has to be visible at a glance.
            let prefix = if self.multiple {
                if ticks.contains(&index) {
                    "[x] "
                } else {
                    "[ ] "
                }
            } else {
                ""
            };
            body.push((is_cursor, format!("{prefix}{}. {}", index + 1, option)));
        }
        if !self.multiple {
            let extra = self.options.len();
            body.push((
                cursor == extra,
                format!("{}. type my own answer", extra + 1),
            ));
        }
        body
    }

    /// The hint row; the tick key is live only while the input line is empty.
    fn hint(&self) -> &str {
        if self.multiple {
            "[↑/↓] move  [Space] tick (empty line)  [Enter] submit  ·  or type your own answer (replaces the ticks)"
        } else {
            "[↑/↓] move  [Enter] select  ·  ↑/↓ to \"type my own answer\" then type"
        }
    }
}

/// Draws the prompt docked above the input line, within a capped row budget.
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

    let body_budget = prompt_rows.saturating_sub(1);
    for (drawn, (is_cursor, text)) in prompt.body(cursor, ticks).iter().enumerate() {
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
            question_style
        } else {
            Style::default()
        };
        let content = clip_to_width(&format!("{marker}{text}"), width);
        draw_spans_at(
            out,
            0,
            menu_start_y + drawn,
            width,
            &[Span::new(content, style)],
        )?;
    }

    let hint_row = menu_start_y + body_budget;
    if hint_row < menu_start_y + prompt_rows {
        draw_spans_at(
            out,
            0,
            hint_row,
            width,
            &[Span::new(
                clip_to_width(prompt.hint(), width),
                Style::fg(Color::DarkGrey),
            )],
        )?;
    }
    Ok(())
}

/// The open decision modal and the cursor to render it with.
pub(super) fn decision_modal(app: &App) -> Option<(&DecisionPrompt, usize)> {
    let prompt = app.decision_prompt()?;
    Some((prompt, app.decision_cursor()))
}
