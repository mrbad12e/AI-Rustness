//! Pure rendering: takes an [`App`] and writes ANSI to any writer.
//!
//! Transcript entries carry width-independent Markdown blocks. The transcript
//! module wraps them for the current terminal width, so prose reflows on resize
//! instead of carrying stale line breaks. Wrapping is word-aware; only words
//! wider than the available space are split.

use std::io::{self, Write};

use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{
    Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{Clear, ClearType};

use crate::app::{
    App, ContextLevel, PanelLayout, PanelSection, PanelSectionLayout, PickerKind, SubagentStatus,
};
use crate::markdown::{Span, Style};

mod commands;
mod decision;
mod input;
mod mentions;
mod panel;
mod permission;
mod picker;
mod shells;
mod subagents;
mod table;
mod todos;
mod transcript;
mod wrap;
mod agent_form;

use commands::draw_commands;
use decision::{
    decision_modal, draw_decision_prompt, draw_decisions_pane, decisions_status,
};
use input::draw_input;
use permission::draw_permission;
use picker::draw_picker;
use shells::draw_shells;
use subagents::{draw_subagents_pane, subagents_status};
use todos::{draw_todos_pane, todos_pane_height, todos_status};
pub use transcript::{cached_wrapped_lines, wrapped_lines};
use wrap::{clip_to_width, spans_width, text_width};

const INPUT_PREFIX: &str = "❯ ";
const SPINNER: [char; 4] = ['|', '/', '-', '\\'];
/// Below this width the docked TODO pane is skipped entirely; the status-line
/// gauge is the narrow-terminal fallback, so nothing is lost.
const TODO_PANE_MIN_WIDTH: usize = 72;
/// The pane takes about a third of the width, within these bounds, and never
/// leaves the transcript less than 40 columns.
const TODO_PANE_MIN_COLS: usize = 24;
const TODO_PANE_MAX_COLS: usize = 40;
const TRANSCRIPT_MIN_COLS: usize = 40;

/// Below this transcript width a scrollbar would cost too much of the text, so
/// it is skipped.
const SCROLLBAR_MIN_WIDTH: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub x: u16,
    pub y: u16,
    /// `false` on screens with no editable field, so the terminal cursor is
    /// hidden instead of blinking at the edge of a read-only panel.
    pub visible: bool,
}

impl Cursor {
    pub(crate) fn visible(x: u16, y: u16) -> Self {
        Self {
            x,
            y,
            visible: true,
        }
    }

    pub(crate) fn hidden() -> Self {
        Self {
            x: 0,
            y: 0,
            visible: false,
        }
    }
}

/// One already-wrapped line of transcript.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RenderedLine {
    pub spans: Vec<Span>,
}

impl RenderedLine {
    pub fn text(&self) -> String {
        self.spans.iter().map(|span| span.text.as_str()).collect()
    }

    pub fn width(&self) -> usize {
        spans_width(&self.spans)
    }

    fn blank() -> Self {
        Self { spans: Vec::new() }
    }
}

/// Draws the whole screen and returns where the terminal cursor should sit.
pub fn draw(out: &mut impl Write, app: &mut App, width: u16, height: u16) -> io::Result<Cursor> {
    let width = width.max(1) as usize;
    let height = height.max(1) as usize;

    queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;

    // The agent form owns the whole screen; the chat transcript, status line,
    // and input are not drawn while it is open.
    if app.agent_form().is_some() {
        return agent_form::draw_agent_form(out, app, width, height);
    }

    // Determine how many rows the multi-line chat input needs so we can wrap
    // long messages across several lines at the bottom of the screen. Keep at
    // least one row for the title and one for the status line.
    let prefix_width = text_width(INPUT_PREFIX);
    let available = width.saturating_sub(prefix_width + 1).max(1);
    let desired_input_rows = input::layout(app.input(), available).rows.len();
    let max_input_rows = height.saturating_sub(2).max(1);
    let input_rows = desired_input_rows.min(max_input_rows);

    // Slash-command and `@`-mention suggestions live in the composer: they
    // occupy rows directly above the input instead of floating over the
    // transcript. Only one is ever open, so they share the same rows.
    let menu_capacity = height.saturating_sub(input_rows + 2);
    let command_rows = app
        .command_menu()
        .map(|menu| menu.items.len().min(commands::MAX_ROWS).min(menu_capacity))
        .unwrap_or(0);
    let mention_rows = if command_rows == 0 {
        app.mention_menu()
            .map(|menu| menu.items.len().min(mentions::MAX_ROWS).min(menu_capacity))
            .unwrap_or(0)
    } else {
        0
    };
    let menu_rows = command_rows.max(mention_rows);

    // The decision prompt docks directly above the input line, sharing the
    // composer rows with the command and mention menus (only one of the three
    // is ever open). It takes precedence over them while it is open, so the
    // status line and transcript shrink by `prompt_rows` instead of the prompt
    // drawing over them. Row budget: question + optional context + one row per
    // option + a hint row, plus the extra "(N+1) type my own answer" row that
    // only a single-select prompt has.
    let prompt_rows = app
        .decision_prompt()
        .map(|prompt| {
            let mut rows = 1usize; // question
            if !prompt.context.is_empty() {
                rows += 1;
            }
            rows += prompt.options.len(); // one row per option
            if !prompt.multiple {
                rows += 1; // the extra "type my own answer" row
            }
            rows += 1; // hint row
            rows.min(menu_capacity)
        })
        .unwrap_or(0);

    // While a decision is pending the whole right column is hidden: the
    // todos/sub-agents/decisions pane must not take space away from the
    // question. The ambient pane still has its job when no turn is blocked.
    let prompt_open = app.decision_prompt().is_some();
    let todo_wants = !prompt_open && app.todos_panel() && width >= TODO_PANE_MIN_WIDTH;
    let subagent_wants = !prompt_open && app.subagents_panel() && width >= TODO_PANE_MIN_WIDTH;
    let decisions_wants = !prompt_open && app.decisions_panel() && width >= TODO_PANE_MIN_WIDTH;
    let pane_visible = todo_wants || subagent_wants || decisions_wants;
    let pane_width = if pane_visible {
        (width / 3)
            .clamp(TODO_PANE_MIN_COLS, TODO_PANE_MAX_COLS)
            .min(width.saturating_sub(TRANSCRIPT_MIN_COLS))
    } else {
        0
    };
    let body_width = width.saturating_sub(pane_width + usize::from(pane_visible));

    let menu_rows = menu_rows.max(prompt_rows);
    let status_y = height.saturating_sub(input_rows + 1 + menu_rows);
    let menu_start_y = status_y + 1;
    let input_start_y = height.saturating_sub(input_rows);

    // A focused sub-agent takes over the transcript body, so its breadcrumb in
    // the title is the only thing that says which view is on screen.
    let title = match app.focused_subagent() {
        Some(row) => {
            let name = if row.agent.trim().is_empty() {
                "general"
            } else {
                row.agent.as_str()
            };
            format!("{} \u{25b8} {name} (subagent)", app.title())
        }
        None => app.title().to_string(),
    };
    draw_text(
        out,
        0,
        width,
        Style {
            fg: Some(Color::Cyan),
            bold: true,
            ..Style::default()
        },
        &title,
    )?;

    // A scrollbar is always given its own column (when the transcript is wide
    // enough) instead of being painted over the text or only reserving space
    // once overflow appears. Reserving up front means the wrap cache is keyed
    // by a steady width and the text does not reflow the first time a long
    // session starts scrolling, or when mouse capture lets go for a copy.
    let scrollbar_width = usize::from(body_width >= SCROLLBAR_MIN_WIDTH);
    let text_width = body_width.saturating_sub(scrollbar_width).max(1);

    // Fills each entry's layout cache as it goes, so a repaint only wraps the
    // entries that actually changed. Narrowing for the pane misses the cache
    // once; it is stable from then on.
    let show_tool_output = app.shows_tool_output();
    let (lines, entry_indices) =
        cached_wrapped_lines(app.transcript_entries_mut(), text_width, show_tool_output);
    let transcript_rows = status_y.saturating_sub(1);
    let max_scroll = lines.len().saturating_sub(transcript_rows);

    // When the reader is scrolled up and new output arrives below, grow the
    // offset by the same number of lines so the visible region stays put.
    // `revision` avoids doing this for a pure terminal resize.
    if !app.follow() && app.revision() != app.last_revision() {
        let growth = max_scroll.saturating_sub(app.last_max_scroll());
        if growth > 0 {
            app.set_rendered_scroll(app.scroll().saturating_add(growth));
        }
    }
    app.set_render_state(app.revision(), max_scroll);

    let scroll = app.scroll().min(max_scroll);
    app.set_rendered_scroll(scroll);
    let end = lines.len().saturating_sub(scroll);
    let start = end.saturating_sub(transcript_rows);
    debug_assert_eq!(entry_indices.len(), lines.len());
    app.row_to_entry = entry_indices[start..end].to_vec();
    for (row, line) in lines[start..end].iter().enumerate() {
        draw_spans(out, 1 + row, text_width, &line.spans)?;
    }
    if scrollbar_width > 0 {
        draw_scrollbar(
            out,
            text_width,
            1,
            end - start,
            lines.len(),
            scroll,
            // The column stays reserved either way, so releasing the mouse does
            // not reflow the transcript; it only stops being painted. See
            // `draw_scrollbar` for why that is what copy needs.
            app.mouse_capture(),
        )?;
    }

    // Layout constants for the shared right column.
    const SECTION_TITLE: usize = 1;
    const SUBAGENT_MIN_ROWS: usize = 3;

    // Drawn after the transcript, and without clearing: `draw_spans` wipes to
    // end of line from column 0, which would erase a side-by-side pane. The
    // whole screen is cleared each frame, so stale cells are not a concern.
    // Clicks on the pane focus a child's transcript; the renderer records each
    // row it draws so a later click knows which child it landed on.
    let mut subagent_hits = Vec::new();
    // The docked column's row geometry, so mouse input can tell a panel click
    // or wheel from a transcript one. Reset every frame: a hidden pane must not
    // keep last frame's clickable regions.
    let mut panel_layout = PanelLayout {
        x: body_width + 2,
        sections: Vec::new(),
    };
    if pane_visible {
        let separator = Style::fg(Color::DarkGrey);
        for row in 1..status_y {
            draw_text_at(out, body_width, row, 1, separator, "│")?;
        }

        let pane_top = 1;
        let pane_bottom = status_y.saturating_sub(1);
        let pane_rows = pane_bottom.saturating_sub(pane_top).saturating_add(1);

        // Natural heights: what each section really needs to draw everything it
        // has, and the least it can draw and still be worth showing. A
        // collapsed section is just its title. `todo_natural` counts what
        // `draw_todos_pane` really produces: title, progress row, owner headers
        // and wrapped titles.
        let todo_collapsed = app.todos_pane_collapsed();
        let subagent_collapsed = app.subagents_pane_collapsed();
        let decisions_collapsed = app.decisions_pane_collapsed();
        let decisions_item_count = app.decisions().items.iter().filter(|i| i.answer.is_none()).count();
        let todo_natural = if todo_wants {
            todos_pane_height(app, pane_width.saturating_sub(2))
        } else {
            0
        };
        let todo_min = if todo_wants {
            if todo_collapsed {
                SECTION_TITLE
            } else {
                2
            }
        } else {
            0
        };
        let decisions_natural = if decisions_collapsed {
            SECTION_TITLE
        } else {
            SECTION_TITLE + 1 + decisions_item_count
        };
        let decisions_min = if decisions_wants {
            if decisions_collapsed {
                SECTION_TITLE
            } else {
                2
            }
        } else {
            0
        };
        // Natural height for the sub-agent section: one header line per row
        // (glyph + agent + steps), plus a detail line when the last event is
        // non-empty or the row is still running (it draws `starting…`). This
        // mirrors draw_subagents_pane in render/subagents.rs, which emits two
        // lines per row in those cases — so the section needs that many rows
        // to show every agent instead of collapsing to "… N more".
        let subagent_natural = if subagent_collapsed {
            SECTION_TITLE
        } else {
            SECTION_TITLE
                + app
                    .subagents()
                    .iter()
                    .map(|row| {
                        1 + usize::from(
                            !row.last.is_empty() || matches!(row.status, SubagentStatus::Running),
                        )
                    })
                    .sum::<usize>()
        };
        let subagent_min = if subagent_wants {
            if subagent_collapsed {
                SECTION_TITLE
            } else {
                SUBAGENT_MIN_ROWS
            }
        } else {
            0
        };

        // Split the column between the sections, in priority order: sub-agents
        // win over TODOs win over decisions, since a live delegation is live
        // state and pending decisions are ambient state. Each shown section
        // costs a divider row, charged out of `pane_rows` here instead of being
        // drawn outside the budget.
        let (todo_rows, subagent_rows, decisions_rows) = split_column(
            [
                (subagent_wants, subagent_min, subagent_natural, subagent_collapsed),
                (todo_wants, todo_min, todo_natural, todo_collapsed),
                (decisions_wants, decisions_min, decisions_natural, decisions_collapsed),
            ],
            pane_rows,
        );

        let mut row = pane_top;

        // Decisions section on top.
        if decisions_rows > 0 {
            let decisions_bottom = row.saturating_add(decisions_rows).saturating_sub(1);
            draw_decisions_pane(
                out,
                app,
                body_width + 2,
                pane_width.saturating_sub(2),
                row,
                decisions_bottom,
            )?;
            panel_layout.sections.push(PanelSectionLayout {
                section: PanelSection::Decisions,
                top: row,
                bottom: decisions_bottom,
            });
            row = decisions_bottom.saturating_add(1);
        }

        // Divider rule between sections when both are visible. The pane
        // content spans body_width+1 ..= body_width+pane_width and the │
        // separator sits at body_width, so ├ replaces │ on the divider row
        // and ─ runs across the whole pane. draw_text_at clips to width and
        // never pads, so nothing spills past the pane edge.
        if decisions_rows > 0 && (todo_rows > 0 || subagent_rows > 0) {
            let rule = format!("├{}", "─".repeat(pane_width));
            draw_text_at(out, body_width, row, pane_width + 1, separator, &rule)?;
            row = row.saturating_add(1);
        }

        // TODO section below decisions.
        if todo_rows > 0 {
            let todo_bottom = row.saturating_add(todo_rows).saturating_sub(1);
            draw_todos_pane(
                out,
                app,
                body_width + 2,
                pane_width.saturating_sub(2),
                row,
                todo_bottom,
            )?;
            panel_layout.sections.push(PanelSectionLayout {
                section: PanelSection::Todos,
                top: row,
                bottom: todo_bottom,
            });
            row = todo_bottom.saturating_add(1);
        }

        // Divider rule between sections when both are visible.
        if todo_rows > 0 && subagent_rows > 0 {
            let rule = format!("├{}", "─".repeat(pane_width));
            draw_text_at(out, body_width, row, pane_width + 1, separator, &rule)?;
            row = row.saturating_add(1);
        }

        // Sub-agent section below (or filling the column when alone).
        if subagent_rows > 0 {
            let subagent_bottom = row.saturating_add(subagent_rows).saturating_sub(1);
            subagent_hits = draw_subagents_pane(
                out,
                app,
                body_width + 2,
                pane_width.saturating_sub(2),
                row,
                subagent_bottom,
            )?;
            panel_layout.sections.push(PanelSectionLayout {
                section: PanelSection::Subagents,
                top: row,
                bottom: subagent_bottom,
            });
        }
    }
    app.set_subagent_hits(subagent_hits);
    app.set_panel_layout(panel_layout);

    if height >= 2 {
        draw_spans(out, status_y, width, &status_line(app, width))?;
    }

    // The decision prompt interrupts the screen: it is drawn after everything
    // else so it cannot be hidden behind other overlays, like the permission
    // panel. It docks directly above the input line, sharing the composer rows
    // with the command and mention menus (only one is ever open).
    if let Some((prompt, cursor)) = decision_modal(app) {
        let ticks = app.decision_ticks();
        draw_decision_prompt(
            out,
            app,
            prompt,
            cursor,
            &ticks,
            width,
            menu_start_y,
            prompt_rows,
        )?;
    }

    if let Some(picker) = app.picker() {
        draw_picker(out, picker, width, status_y)?;
    }
    if app.shell_picker().is_some() {
        draw_shells(out, app, width, status_y)?;
    }
    if app.permission_prompt().is_some() {
        draw_permission(out, app, width, status_y)?;
    }
    // The menus hide themselves while a picker or the shells panel is open.
    if command_rows > 0 {
        draw_commands(out, app, width, menu_start_y, command_rows)?;
    } else if mention_rows > 0 {
        mentions::draw_mentions(out, app, width, menu_start_y, mention_rows)?;
    }

    draw_input(out, app, width, input_start_y, input_rows)
}

/// Splits the docked column's rows between the sections.
///
/// Sections are offered the column in priority order (sub-agents, TODOs,
/// decisions). Each one that is actually drawn costs a row for the divider
/// above it, so that row comes out of the budget here rather than being drawn
/// outside it. A section that cannot get its minimum is dropped (and its own
/// divider is not charged). Any rows left once every shown section has its
/// natural height are split evenly among the expanded shown sections, so the
/// divider sits mid-column instead of the last section being pinned to the
/// bottom.
///
/// `sections` is `[(wants, min_rows, natural, collapsed); 3]` in priority
/// order (sub-agents, TODOs, decisions). The return is
/// `(todo_rows, subagent_rows, decisions_rows)`.
/// Unit-tested from `crates/tui/test/tui.rs`.
pub(crate) fn split_column(
    sections: [(bool, usize, usize, bool); 3],
    pane_rows: usize,
) -> (usize, usize, usize) {
    // `shown` holds (section index, min_rows, natural, collapsed) for each
    // section that actually fits, in priority order. Admission reserves both the
    // divider and the minimum out of the running budget, so the minimums of the
    // shown sections always collectively fit.
    let mut shown: Vec<(usize, usize, usize, bool)> = Vec::new();
    let mut remaining = pane_rows;

    for (index, (wants, min_rows, natural, collapsed)) in sections.into_iter().enumerate() {
        if !wants {
            continue;
        }
        let divider = usize::from(!shown.is_empty());
        let needed = min_rows.saturating_add(divider);
        if remaining < needed {
            continue;
        }
        remaining = remaining.saturating_sub(needed);
        shown.push((index, min_rows, natural, collapsed));
    }

    if shown.is_empty() {
        return (0, 0, 0);
    }

    // A lone section takes the whole column (historical behaviour).
    if shown.len() == 1 {
        let mut rows = [0usize; 3];
        rows[shown[0].0] = pane_rows;
        return (rows[1], rows[0], rows[2]);
    }

    // Every shown section already has its minimum reserved; `remaining` is the
    // true leftover surplus (dividers and minimums are already paid for).
    let mut rows: Vec<usize> = shown.iter().map(|(_, min, _, _)| *min).collect();
    let mut surplus = remaining;
    loop {
        let expanded: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(i, row)| !shown[*i].3 && **row < shown[*i].2)
            .map(|(i, _)| i)
            .collect();
        if expanded.is_empty() || surplus == 0 {
            break;
        }
        let share = surplus / expanded.len();
        if share == 0 {
            // One row each, round-robin, until the surplus is gone or every
            // expanded section has its natural height.
            let mut given = 0;
            for &i in &expanded {
                if surplus == 0 {
                    break;
                }
                if rows[i] < shown[i].2 {
                    rows[i] += 1;
                    surplus -= 1;
                    given += 1;
                }
            }
            if given == 0 {
                break;
            }
        } else {
            let mut given = 0;
            for &i in &expanded {
                let add = share.min(shown[i].2.saturating_sub(rows[i]));
                if add > 0 {
                    rows[i] += add;
                    surplus -= add;
                    given += 1;
                }
            }
            if given == 0 {
                break;
            }
        }
    }

    // Split whatever is left evenly among the expanded shown sections: base +
    // one for the first `extra % count` of them. Collapsed sections keep their
    // single title row.
    if surplus > 0 {
        let expanded: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(i, _)| !shown[*i].3)
            .map(|(i, _)| i)
            .collect();
        if !expanded.is_empty() {
            let base = surplus / expanded.len();
            let extra = surplus % expanded.len();
            for (offset, &i) in expanded.iter().enumerate() {
                rows[i] += base + usize::from(offset < extra);
            }
        }
    }

    // Dividers sit between shown sections: `shown.len() - 1` of them.
    debug_assert!(
        rows.iter().sum::<usize>() + shown.len().saturating_sub(1) <= pane_rows,
        "section rows plus dividers must not exceed the column: {rows:?} + {} <= {pane_rows}",
        shown.len().saturating_sub(1)
    );

    // Map back to (todo_rows, subagent_rows, decisions_rows): shown is in
    // priority order (index 0 = sub-agents, 1 = TODOs, 2 = decisions).
    let mut todo_rows = 0;
    let mut subagent_rows = 0;
    let mut decisions_rows = 0;
    for ((index, _, _, _), row) in shown.iter().zip(rows.iter()) {
        match *index {
            0 => subagent_rows = *row,
            1 => todo_rows = *row,
            2 => decisions_rows = *row,
            _ => {}
        }
    }
    (todo_rows, subagent_rows, decisions_rows)
}

fn draw_text(
    out: &mut impl Write,
    row: usize,
    width: usize,
    style: Style,
    text: &str,
) -> io::Result<()> {
    draw_spans(out, row, width, &[Span::new(text, style)])
}

/// The thumb's `(start, height)` inside a `rows`-tall track, or `None` when the
/// content fits and no scrollbar is drawn.
///
/// `scroll` is measured from the bottom, matching [`App::scroll`], so the thumb
/// sits at the bottom while the view is following new output.
pub(crate) fn scrollbar_thumb(
    total: usize,
    rows: usize,
    scroll: usize,
) -> Option<(usize, usize)> {
    if rows == 0 || total <= rows {
        return None;
    }
    let max_scroll = total - rows;
    // Proportional, but never smaller than one cell, so a huge transcript still
    // has a grabbable position.
    let height = (rows * rows / total).clamp(1, rows);
    let travel = rows - height;
    let top = max_scroll.saturating_sub(scroll.min(max_scroll));
    let start = top * travel / max_scroll;
    Some((start, height))
}

/// Draws the transcript's scrollbar in its reserved column.
///
/// Only the thumb is painted, never a full-height track. A terminal's selection
/// copies every *character* in the dragged rectangle, so the old track put a
/// `│` on every row of a copied command or URL and a multi-line paste came out
/// broken. Blank cells copy as nothing, so one `┃` on the rows the thumb covers
/// is the most that can leak into a paste.
///
/// Nothing at all is painted while mouse capture is released: `/mouse off` (or
/// Ctrl-G) is the documented copy path, and a scrollbar nothing can click is
/// only something to copy by accident. The column stays reserved so the text
/// does not reflow when capture is toggled.
fn draw_scrollbar(
    out: &mut impl Write,
    x: usize,
    top: usize,
    rows: usize,
    total: usize,
    scroll: usize,
    visible: bool,
) -> io::Result<()> {
    if !visible {
        return Ok(());
    }
    let Some((thumb_start, thumb_height)) = scrollbar_thumb(total, rows, scroll) else {
        return Ok(());
    };
    let thumb = Style::fg(Color::Cyan);
    for row in 0..rows {
        if row >= thumb_start && row < thumb_start + thumb_height {
            draw_text_at(out, x, top + row, 1, thumb, "┃")?;
        }
    }
    Ok(())
}

/// Draws text at a column, clipped to `width`. Used by the docked TODO pane,
/// which must not touch the transcript columns.
pub(super) fn draw_text_at(
    out: &mut impl Write,
    x: usize,
    row: usize,
    width: usize,
    style: Style,
    text: &str,
) -> io::Result<()> {
    draw_spans_at(out, x, row, width, &[Span::new(text, style)])
}

fn draw_spans(out: &mut impl Write, row: usize, width: usize, spans: &[Span]) -> io::Result<()> {
    queue!(out, MoveTo(0, row as u16), Clear(ClearType::UntilNewLine))?;
    write_spans(out, width, spans)
}

/// Draws spans from column `x` without clearing the rest of the row.
pub(super) fn draw_spans_at(
    out: &mut impl Write,
    x: usize,
    row: usize,
    width: usize,
    spans: &[Span],
) -> io::Result<()> {
    queue!(out, MoveTo(x as u16, row as u16))?;
    write_spans(out, width, spans)
}

fn write_spans(out: &mut impl Write, width: usize, spans: &[Span]) -> io::Result<()> {
    let mut remaining = width;
    for span in spans {
        if remaining == 0 {
            break;
        }
        let text = clip_to_width(&span.text, remaining);
        if text.is_empty() {
            continue;
        }
        let used = text_width(&text);
        queue!(out, ResetColor, SetAttribute(Attribute::Reset))?;
        if let Some(background) = span.style.bg {
            queue!(out, SetBackgroundColor(background))?;
        }
        if let Some(foreground) = span.style.fg {
            queue!(out, SetForegroundColor(foreground))?;
        }
        if span.style.bold {
            queue!(out, SetAttribute(Attribute::Bold))?;
        }
        if span.style.italic {
            queue!(out, SetAttribute(Attribute::Italic))?;
        }
        if span.style.underline {
            queue!(out, SetAttribute(Attribute::Underlined))?;
        }
        if span.style.crossed {
            queue!(out, SetAttribute(Attribute::CrossedOut))?;
        }
        if span.style.dim {
            queue!(out, SetAttribute(Attribute::Dim))?;
        }
        queue!(out, Print(text))?;
        remaining = remaining.saturating_sub(used);
    }

    queue!(out, ResetColor, SetAttribute(Attribute::Reset))
}

fn status_line(app: &App, width: usize) -> Vec<Span> {
    let base = Style {
        fg: Some(Color::DarkGrey),
        ..Style::default()
    };
    if let Some(picker) = app.picker() {
        let hint = match picker.kind {
            PickerKind::Sessions => "Sessions  ·  ↑/↓ move  ·  Enter open  ·  Esc close",
            PickerKind::Rewind => "Rewind  ·  ↑/↓ move  ·  Enter jump  ·  Esc close",
        };
        return vec![Span::new(clip_to_width(hint, width), base)];
    }
    if app.shell_picker().is_some() {
        return vec![Span::new(
            clip_to_width(
                "Shells  ·  ↑/↓ move  ·  Ctrl-D kill  ·  Ctrl-B/Esc close",
                width,
            ),
            base,
        )];
    }
    if app.permission_prompt().is_some() {
        return vec![Span::new(
            clip_to_width(
                "Permission  ·  y allow once  ·  a allow for this session  ·  n deny",
                width,
            ),
            base,
        )];
    }
    if let Some(menu) = app.command_menu() {
        return vec![Span::new(
            clip_to_width(
                &format!(
                    "Commands {}/{}  ·  ↑/↓ move  ·  Enter run  ·  Tab complete  ·  Esc close",
                    menu.selected + 1,
                    menu.items.len()
                ),
                width,
            ),
            base,
        )];
    }
    if let Some(menu) = app.mention_menu() {
        return vec![Span::new(
            clip_to_width(
                &format!(
                    "Mentions {}/{}  ·  ↑/↓ move  ·  Enter/Tab insert  ·  Esc close",
                    menu.selected + 1,
                    menu.items.len()
                ),
                width,
            ),
            base,
        )];
    }

    // The TODO gauge leads the line: it is the only ambient signal that a plan
    // exists, and the mode flags already consume ~36 columns, which used to
    // push it off narrow terminals and make the pane look inert. The rest of the
    // hints still come last because anything after them is clipped away.
    let mut spans = Vec::new();
    if app.busy() {
        let spinner = SPINNER[(app.tick_count() as usize) % SPINNER.len()];
        spans.push(Span::new(format!("{} working…  ", spinner), base));
    }

    // Taking over the transcript body hides the session's own output, so name
    // the view and the way out at the front where it cannot be clipped away.
    if let Some(row) = app.focused_subagent() {
        let name = if row.agent.trim().is_empty() {
            "general"
        } else {
            row.agent.as_str()
        };
        spans.push(Span::new(
            format!("\u{25b8} {name} · Esc back  "),
            Style {
                fg: Some(Color::Cyan),
                bold: true,
                ..Style::default()
            },
        ));
    }

    if let Some((text, style)) = todos_status(app) {
        spans.push(Span::new(text, style));
        spans.push(Span::new("  ", base));
    }

    if let Some((text, style)) = decisions_status(app) {
        spans.push(Span::new(text, style));
        spans.push(Span::new("  ", base));
    }

    if let Some((text, style)) = subagents_status(app) {
        spans.push(Span::new(text, style));
        spans.push(Span::new("  ", base));
    }

    let mut modes = format!(
        "thinking:{}  stream:{}  tools:{}",
        if app.thinking() { "ON" } else { "OFF" },
        if app.stream() { "ON" } else { "OFF" },
        if app.shows_tool_output() {
            "shown"
        } else {
            "hidden"
        }
    );
    if !app.mouse_capture() {
        modes = format!("{}  mouse:off", modes);
    }
    let running = app.running_shells();
    if running > 0 {
        let shells = if running == 1 { "shell" } else { "shells" };
        modes = format!("{}  {} {} running", modes, running, shells);
    }
    spans.push(Span::new(modes, base));

    if let Some(usage) = app.context_usage() {
        spans.push(Span::new("  ctx ", base));
        spans.push(Span::new(usage.text.clone(), context_style(usage.level)));
    }

    if app.busy() {
        // While a child's transcript is focused, Esc goes back to the session
        // (that arm wins in `handle_key`), so the interrupt hint belongs only on
        // the session's own transcript — two Esc hints on one line contradicted
        // each other.
        if app.focused_subagent().is_none() {
            spans.push(Span::new("  Enter steer  Esc to interrupt", base));
        } else {
            spans.push(Span::new("  Enter steer", base));
        }
    } else {
        // The mouse hint leads the line: the rest is clipped on narrow
        // terminals. `/mouse` and Shift+drag are the two paths that cannot
        // collide with an editor's Ctrl-G.
        spans.push(Span::new(
            if app.mouse_capture() {
                "  /mouse select  Ctrl-B shells"
            } else {
                "  /mouse on  Shift+drag copy"
            },
            base,
        ));
    }
    if app.scroll() > 0 {
        spans.push(Span::new("  ↑ scrolled (Ctrl-End bottom)", base));
    }
    spans
}

fn context_style(level: ContextLevel) -> Style {
    match level {
        ContextLevel::Normal => Style::fg(Color::DarkGrey),
        ContextLevel::Warning => Style {
            fg: Some(Color::Yellow),
            bold: true,
            ..Style::default()
        },
        ContextLevel::Critical => Style {
            fg: Some(Color::Red),
            bold: true,
            ..Style::default()
        },
    }
}
