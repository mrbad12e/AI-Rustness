//! Pure rendering: takes an [`App`] and writes ANSI to any writer.

use std::borrow::Cow;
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

mod admin;
mod agent_form;
mod commands;
mod decision;
mod input;
mod mentions;
mod palette;
mod panel;
mod permission;
mod picker;
mod progress;
mod shells;
mod subagents;
mod table;
mod todos;
mod transcript;
pub(crate) mod wrap;

use commands::draw_commands;
use decision::{
    decision_modal, draw_decision_prompt, draw_decisions_pane, decisions_status,
};
use input::{draw_input, InputLayout};
use shells::draw_shells;
use subagents::{draw_subagents_pane, subagents_status};
use todos::{draw_todos_pane, todos_pane_height, todos_status};
pub use transcript::{cached_wrapped_lines, wrapped_lines};
use wrap::{clip_to_width, spans_width, text_width};

const INPUT_PREFIX: &str = "❯ ";
/// Below this width the docked TODO pane is skipped; the status-line gauge is
/// the narrow-terminal fallback.
const TODO_PANE_MIN_WIDTH: usize = 72;
const TODO_PANE_MIN_COLS: usize = 24;
const TODO_PANE_MAX_COLS: usize = 40;
const TRANSCRIPT_MIN_COLS: usize = 40;
/// A docked section's title row, which is also its collapse toggle.
const SECTION_TITLE: usize = 1;
/// The least a sub-agent section is worth showing: header plus one detail row.
const SUBAGENT_MIN_ROWS: usize = 3;

const SCROLLBAR_MIN_WIDTH: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub x: u16,
    pub y: u16,
    /// `false` on a screen with no editable field.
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
    let width = (width.max(1)) as usize;
    let height = (height.max(1)) as usize;
    queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;

    if app.agent_form().is_some() {
        return agent_form::draw_agent_form(out, app, width, height);
    }

    let screen = Screen::new(app, width, height);
    screen.draw_title(out, app)?;
    screen.draw_transcript(out, app)?;
    screen.draw_panel(out, app)?;
    screen.draw_status(out, app)?;
    screen.draw_composer(out, app)
}

/// One frame's geometry: how the terminal is divided between the transcript, the
/// docked right column, the composer overlays and the input line.
struct Screen {
    width: usize,
    height: usize,
    input_rows: usize,
    command_rows: usize,
    mention_rows: usize,
    prompt_rows: usize,
    permission_rows: usize,
    status_y: usize,
    menu_start_y: usize,
    input_start_y: usize,
    body_width: usize,
    pane_visible: bool,
    pane_width: usize,
    text_width: usize,
    scrollbar_width: usize,
}

impl Screen {
    fn new(app: &App, width: usize, height: usize) -> Self {
        // The multi-line input decides how many rows the bottom of the screen
        // takes, so a long message wraps instead of being clipped.
        let prefix_width = text_width(INPUT_PREFIX);
        let available = width.saturating_sub(prefix_width + 1).max(1);
        let desired_input_rows = InputLayout::new(app.input(), available).rows.len();
        let input_rows = desired_input_rows.min(height.saturating_sub(2).max(1));

        // Only one composer overlay is ever open, so they share the same rows.
        let menu_capacity = height.saturating_sub(input_rows + 2);
        let command_rows = app
            .command_menu()
            .map(|menu| menu.items.len().min(palette::MAX_ROWS).min(menu_capacity))
            .unwrap_or(0);
        let mention_rows = if command_rows == 0 {
            app.mention_menu()
                .map(|menu| menu.items.len().min(palette::MAX_ROWS).min(menu_capacity))
                .unwrap_or(0)
        } else {
            0
        };
        let prompt_rows = app
            .decision_prompt()
            .map(|prompt| {
                let mut rows = 1 + usize::from(!prompt.context.is_empty()) + prompt.options.len();
                rows += usize::from(!prompt.multiple) + 1;
                rows.min(menu_capacity)
            })
            .unwrap_or(0);
        // The permission band docks in the same rows as the decision prompt: a
        // tool call waiting on an answer occupies the composer the way a
        // question does, so it shares their `Rect` instead of floating over the
        // transcript. A decision prompt, if both are somehow open, wins the rows.
        //
        // An administrative request uses the same slot: only one of the two can
        // ever be open (each closes the other), and giving it its own rows would
        // mean two bands competing for the same place above the composer.
        let permission_rows = if prompt_rows > 0 {
            0
        } else if let Some(prompt) = app.permission_prompt() {
            prompt.height(width).min(menu_capacity)
        } else if let Some(prompt) = app.admin_prompt() {
            prompt.height(width).min(menu_capacity)
        } else {
            0
        };

        let prompt_open = app.decision_prompt().is_some();
        let wide_enough = width >= TODO_PANE_MIN_WIDTH;
        let pane_visible =
            !prompt_open && wide_enough && (app.todos_panel() || app.subagents_panel() || app.decisions_panel());
        let pane_width = if pane_visible {
            (width / 3)
                .clamp(TODO_PANE_MIN_COLS, TODO_PANE_MAX_COLS)
                .min(width.saturating_sub(TRANSCRIPT_MIN_COLS))
        } else {
            0
        };
        let body_width = width.saturating_sub(pane_width + usize::from(pane_visible));

        // Reserved up front, so the wrap cache is keyed by a steady width.
        let scrollbar_width = usize::from(body_width >= SCROLLBAR_MIN_WIDTH);
        let text_width = body_width.saturating_sub(scrollbar_width).max(1);

        let menu_rows = command_rows.max(mention_rows).max(prompt_rows).max(permission_rows);
        let status_y = height.saturating_sub(input_rows + 1 + menu_rows);
        Self {
            width,
            height,
            input_rows,
            command_rows,
            mention_rows,
            prompt_rows,
            permission_rows,
            status_y,
            menu_start_y: status_y + 1,
            input_start_y: height.saturating_sub(input_rows),
            body_width,
            pane_visible,
            pane_width,
            text_width,
            scrollbar_width,
        }
    }

    fn draw_title(&self, out: &mut impl Write, app: &App) -> io::Result<()> {
        draw_text(
            out,
            0,
            self.width,
            Style {
                fg: Some(Color::Cyan),
                bold: true,
                ..Style::default()
            },
            &self.title(app),
        )
    }

    fn title(&self, app: &App) -> String {
        match app.focused_subagent() {
            Some(row) => format!("{} \u{25b8} {} (subagent)", app.title(), row.persona()),
            None => app.title().to_string(),
        }
    }

    /// Wraps the transcript, anchors a scrolled view, and draws the rows that fit.
    fn draw_transcript(&self, out: &mut impl Write, app: &mut App) -> io::Result<()> {
        let show_tool_output = app.shows_tool_output();
        let (lines, entry_indices) =
            cached_wrapped_lines(app.transcript_entries_mut(), self.text_width, show_tool_output);
        let transcript_rows = self.status_y.saturating_sub(1);

        // Growth since the last frame is carried before the offset is clamped, so
        // an anchored view keeps the lines it was showing instead of being thrown
        // to a new bottom. Only growth counts: a resize changes the line count too,
        // and treating that as growth would slide the view sideways.
        // Growth since the last frame is carried before the offset is clamped, so
        // an anchored view keeps the lines it was showing instead of being thrown
        // to a new bottom. Only growth counts: a resize changes the line count too,
        // and treating that as growth would slide the view sideways.
        let growth = if self.text_width == app.view.width() {
            lines.len().saturating_sub(app.view.lines())
        } else {
            0
        };
        app.view.note_growth(growth);
        let scroll = app.view.settle(lines.len(), transcript_rows, self.text_width);

        let end = lines.len().saturating_sub(scroll);
        let start = end.saturating_sub(transcript_rows);
        debug_assert_eq!(entry_indices.len(), lines.len());
        app.row_to_entry = entry_indices[start..end].to_vec();
        for (row, line) in lines[start..end].iter().enumerate() {
            draw_spans(out, 1 + row, self.text_width, &line.spans)?;
        }
        if self.scrollbar_width > 0 {
            draw_scrollbar(
                out,
                self.text_width,
                1,
                end - start,
                lines.len(),
                scroll,
                // The column stays reserved either way, so releasing the mouse
                // does not reflow the transcript; it only stops being painted.
                app.mouse_capture(),
            )?;
        }
        Ok(())
    }

    /// The docked right column, split by row budget.
    fn draw_panel(&self, out: &mut impl Write, app: &mut App) -> io::Result<()> {
        let mut panel_layout = PanelLayout {
            x: self.body_width + 2,
            sections: Vec::new(),
        };
        let mut subagent_hits = Vec::new();
        if !self.pane_visible {
            app.set_subagent_hits(subagent_hits);
            app.set_panel_layout(panel_layout);
            return Ok(());
        }

        // Without clearing: `draw_spans` wipes to end of line from column 0.
        let separator = Style::fg(Color::DarkGrey);
        for row in 1..self.status_y {
            draw_text_at(out, self.body_width, row, 1, separator, "│")?;
        }

        let pane_top = 1;
        let pane_rows = self.status_y.saturating_sub(pane_top);
        let sections = self.section_heights(app);
        let (todo_rows, subagent_rows, decisions_rows) = split_column(sections, pane_rows);

        let x = self.body_width + 2;
        let width = self.pane_width.saturating_sub(2);
        let mut row = pane_top;

        if decisions_rows > 0 {
            let bottom = row + decisions_rows - 1;
            draw_decisions_pane(out, app, x, width, row, bottom)?;
            panel_layout.sections.push(PanelSectionLayout {
                section: PanelSection::Decisions,
                top: row,
                bottom,
            });
            row = bottom + 1;
        }
        if decisions_rows > 0 && (todo_rows > 0 || subagent_rows > 0) {
            self.draw_divider(out, row, separator)?;
            row += 1;
        }
        if todo_rows > 0 {
            let bottom = row + todo_rows - 1;
            draw_todos_pane(out, app, x, width, row, bottom)?;
            panel_layout.sections.push(PanelSectionLayout {
                section: PanelSection::Todos,
                top: row,
                bottom,
            });
            row = bottom + 1;
        }
        if todo_rows > 0 && subagent_rows > 0 {
            self.draw_divider(out, row, separator)?;
            row += 1;
        }
        if subagent_rows > 0 {
            let bottom = row + subagent_rows - 1;
            subagent_hits = draw_subagents_pane(out, app, x, width, row, bottom)?;
            panel_layout.sections.push(PanelSectionLayout {
                section: PanelSection::Subagents,
                top: row,
                bottom,
            });
        }

        app.set_subagent_hits(subagent_hits);
        app.set_panel_layout(panel_layout);
        Ok(())
    }

    /// `[(wants, min_rows, natural, collapsed); 3]` in priority order
    /// (sub-agents, TODOs, decisions).
    fn section_heights(&self, app: &App) -> [(bool, usize, usize, bool); 3] {
        let todo_collapsed = app.todos_pane_collapsed();
        let subagent_collapsed = app.subagents_pane_collapsed();
        let decisions_collapsed = app.decisions_pane_collapsed();
        let todo_wants = app.todos_panel();
        let subagent_wants = app.subagents_panel();
        let decisions_wants = app.decisions_panel();

        let todo_natural = if todo_wants {
            todos_pane_height(app, self.pane_width.saturating_sub(2))
        } else {
            0
        };
        let decisions_items = app
            .decisions()
            .items
            .iter()
            .filter(|item| item.answer.is_none())
            .count();
        let subagent_natural = SECTION_TITLE
            + app
                .subagents()
                .iter()
                .map(|row| {
                    1 + usize::from(
                        !row.last.is_empty() || matches!(row.status, SubagentStatus::Running),
                    )
                })
                .sum::<usize>();

        let minimum = |wants: bool, collapsed: bool, expanded_min: usize| {
            if !wants {
                0
            } else if collapsed {
                SECTION_TITLE
            } else {
                expanded_min
            }
        };

        [
            (
                subagent_wants,
                minimum(subagent_wants, subagent_collapsed, SUBAGENT_MIN_ROWS),
                if subagent_collapsed {
                    SECTION_TITLE
                } else {
                    subagent_natural
                },
                subagent_collapsed,
            ),
            (todo_wants, minimum(todo_wants, todo_collapsed, 2), todo_natural, todo_collapsed),
            (
                decisions_wants,
                minimum(decisions_wants, decisions_collapsed, 2),
                if decisions_collapsed {
                    SECTION_TITLE
                } else {
                    SECTION_TITLE + 1 + decisions_items
                },
                decisions_collapsed,
            ),
        ]
    }

    /// The `├─` rule between two sections.
    fn draw_divider(&self, out: &mut impl Write, row: usize, separator: Style) -> io::Result<()> {
        let rule = format!("├{}", "─".repeat(self.pane_width));
        draw_text_at(out, self.body_width, row, self.pane_width + 1, separator, &rule)
    }

    fn draw_status(&self, out: &mut impl Write, app: &App) -> io::Result<()> {
        if self.height >= 2 {
            let line = StatusBar::new(app, self.width).build();
            draw_spans(out, self.status_y, self.width, &line.spans)?;
        }
        Ok(())
    }

    /// The overlays above the input, then the input itself.
    fn draw_composer(&self, out: &mut impl Write, app: &mut App) -> io::Result<Cursor> {
        if let Some((prompt, cursor)) = decision_modal(app) {
            let ticks = app.decision_ticks();
            draw_decision_prompt(
                out,
                app,
                prompt,
                cursor,
                &ticks,
                self.width,
                self.menu_start_y,
                self.prompt_rows,
            )?;
        }
        if let Some(picker) = app.picker() {
            picker.draw(out, self.width, self.status_y)?;
        }
        if app.shell_picker().is_some() {
            draw_shells(out, app, self.width, self.status_y)?;
        }
        if let Some(prompt) = app.permission_prompt()
            && self.permission_rows > 0
        {
            prompt.draw(out, self.width, self.menu_start_y, self.permission_rows)?;
        }
        // Drawn after the permission band and never at the same time as it: the
        // two prompts close each other, so this only picks the one that is open.
        if app.permission_prompt().is_none()
            && let Some(prompt) = app.admin_prompt()
            && self.permission_rows > 0
        {
            prompt.draw(out, self.width, self.menu_start_y, self.permission_rows)?;
        }
        if self.command_rows > 0 {
            draw_commands(out, app, self.width, self.menu_start_y, self.command_rows)?;
        } else if self.mention_rows > 0 {
            mentions::draw_mentions(out, app, self.width, self.menu_start_y, self.mention_rows)?;
        }
        draw_input(out, app, self.width, self.input_start_y, self.input_rows)
    }
}

/// Splits the docked column's rows between the sections.
///
/// A shown section is charged the divider row above it out of the budget, and a
/// section that cannot get its minimum is dropped. Whatever is left after every
/// shown section reaches its natural height is split evenly among them.
pub(crate) fn split_column(
    sections: [(bool, usize, usize, bool); 3],
    pane_rows: usize,
) -> (usize, usize, usize) {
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

    if shown.len() == 1 {
        let mut rows = [0usize; 3];
        rows[shown[0].0] = pane_rows;
        return (rows[1], rows[0], rows[2]);
    }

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

    debug_assert!(
        rows.iter().sum::<usize>() + shown.len().saturating_sub(1) <= pane_rows,
        "section rows plus dividers must not exceed the column: {rows:?} + {} <= {pane_rows}",
        shown.len().saturating_sub(1)
    );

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
/// content fits. `scroll` is measured from the bottom.
pub(crate) fn scrollbar_thumb(
    total: usize,
    rows: usize,
    scroll: usize,
) -> Option<(usize, usize)> {
    if rows == 0 || total <= rows {
        return None;
    }
    let max_scroll = total - rows;
    let height = (rows * rows / total).clamp(1, rows);
    let travel = rows - height;
    let top = max_scroll.saturating_sub(scroll.min(max_scroll));
    let start = top * travel / max_scroll;
    Some((start, height))
}

/// Draws the transcript's scrollbar thumb in its reserved column.
///
/// Only the thumb is painted: a full-height track put a `│` on every row of a
/// copied command, and a terminal's selection copies every character in the
/// dragged rectangle. Nothing is painted while mouse capture is released, since
/// `/mouse off` is the documented copy path.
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

/// Draws text at a column, clipped to `width`, without touching other columns.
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

/// The status line, assembled from the segments that are open. An overlay
/// replaces the whole line with its own hint.
struct StatusBar<'a> {
    app: &'a App,
    width: usize,
    spans: Vec<Span>,
}

impl<'a> StatusBar<'a> {
    fn new(app: &'a App, width: usize) -> Self {
        Self {
            app,
            width,
            spans: Vec::new(),
        }
    }

    fn build(mut self) -> StatusBar<'a> {
        if let Some(hint) = self.overlay_hint() {
            self.spans.push(self.dim(&hint));
            return self;
        }
        self.push_gauges();
        self.push_modes();
        self.push_context();
        self.push_hints();
        self
    }

    fn overlay_hint(&self) -> Option<Cow<'_, str>> {
        if let Some(picker) = self.app.picker() {
            return Some(Cow::Borrowed(match picker.kind {
                PickerKind::Sessions => "Sessions  ·  ↑/↓ move  ·  Enter open  ·  Esc close",
                PickerKind::Rewind => "Rewind  ·  ↑/↓ move  ·  Enter jump  ·  Esc close",
                PickerKind::Models => "Models  ·  ↑/↓ move  ·  Enter switch  ·  Esc close",
            }));
        }
        if self.app.shell_picker().is_some() {
            return Some(Cow::Borrowed("Shells  ·  ↑/↓ move  ·  Ctrl-D kill  ·  Ctrl-B/Esc close"));
        }
        if let Some(menu) = self.app.command_menu() {
            return Some(Cow::Owned(format!(
                "Commands {}/{}  ·  ↑/↓ move  ·  Enter run  ·  Tab complete  ·  Esc close",
                menu.selected + 1,
                menu.items.len()
            )));
        }
        if let Some(menu) = self.app.mention_menu() {
            return Some(Cow::Owned(format!(
                "Mentions {}/{}  ·  ↑/↓ move  ·  Enter/Tab insert  ·  Esc close",
                menu.selected + 1,
                menu.items.len()
            )));
        }
        None
    }

    /// The gauges lead the line, so a live delegation is not clipped off a narrow
    /// terminal by the mode flags.
    fn push_gauges(&mut self) {
        if self.app.busy() {
            self.spans.push(self.dim("Working…  "));
        }
        if let Some(row) = self.app.focused_subagent() {
            self.spans.push(Span::new(
                format!("\u{25b8} {} · Esc back  ", row.persona()),
                Style {
                    fg: Some(Color::Cyan),
                    bold: true,
                    ..Style::default()
                },
            ));
        }
        for gauge in [
            todos_status(self.app),
            decisions_status(self.app),
            subagents_status(self.app),
        ]
        .into_iter()
        .flatten()
        {
            self.spans.push(Span::new(gauge.0, gauge.1));
            self.spans.push(self.dim("  "));
        }
    }

    fn push_modes(&mut self) {
        let mut modes = format!(
            "thinking:{}  stream:{}  tools:{}",
            if self.app.thinking() { "ON" } else { "OFF" },
            if self.app.stream() { "ON" } else { "OFF" },
            if self.app.shows_tool_output() {
                "shown"
            } else {
                "hidden"
            }
        );
        if !self.app.mouse_capture() {
            modes.push_str("  mouse:off");
        }
        let running = self.app.running_shells();
        if running > 0 {
            modes.push_str(&format!("  {running} {} running", if running == 1 { "shell" } else { "shells" }));
        }
        self.spans.push(self.dim(&modes));
    }

    fn push_context(&mut self) {
        if let Some(usage) = self.app.context_usage() {
            self.spans.push(self.dim("  ctx "));
            self.spans.push(Span::new(
                usage.text.clone(),
                context_style(usage.level),
            ));
        }
    }

    fn push_hints(&mut self) {
        if self.app.busy() {
            self.spans.push(self.dim(if self.app.focused_subagent().is_none() {
                "  Enter steer  Ctrl-B background  Esc interrupt"
            } else {
                "  Enter steer"
            }));
        } else {
            self.spans.push(self.dim(if self.app.mouse_capture() {
                "  /mouse select  Ctrl-B shells"
            } else {
                "  /mouse on  Shift+drag copy"
            }));
        }
        if self.app.scroll() > 0 {
            self.spans.push(self.dim("  ↑ scrolled (Ctrl-End bottom)"));
        }
    }

    fn dim(&self, text: &str) -> Span {
        Span::new(
            clip_to_width(text, self.width),
            Style {
                fg: Some(Color::DarkGrey),
                ..Style::default()
            },
        )
    }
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
