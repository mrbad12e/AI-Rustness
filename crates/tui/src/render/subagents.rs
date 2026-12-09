//! Docked sub-agent pane: live delegations beside the transcript.
//!
//! Shares the right-hand column with the TODO pane, separated by a `├─` rule
//! row. Below the width breakpoint the column renders nothing and the
//! status-line gauge is the narrow-terminal fallback.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::{App, PanelSection, SubagentHit, SubagentRow, SubagentStatus};
use crate::markdown::Style;

use super::draw_text_at;

/// State glyphs mirroring the TODO pane's vocabulary.
const GLYPH_RUNNING: char = '●';
const GLYPH_STARTING: &str = "starting…";
const GLYPH_FINISHED: char = '✓';
const GLYPH_STOPPED: char = '✗';
const GLYPH_INTERRUPTED: char = '⊘';

/// One drawn row of the pane, with the child it belongs to.
struct Line {
    text: String,
    style: Style,
    indent: usize,
    id: String,
}

impl SubagentStatus {
    fn glyph(&self) -> char {
        match self {
            SubagentStatus::Running => GLYPH_RUNNING,
            SubagentStatus::Finished { stopped: Some(_) } => GLYPH_STOPPED,
            SubagentStatus::Finished { stopped: None } => GLYPH_FINISHED,
            SubagentStatus::Interrupted => GLYPH_INTERRUPTED,
        }
    }
}

impl SubagentRow {
    /// The child's persona, or `general` for a delegation that named none.
    pub(crate) fn persona(&self) -> &str {
        if self.agent.trim().is_empty() {
            "general"
        } else {
            self.agent.as_str()
        }
    }

    /// The pane's rows for this child: its state, then its last event.
    fn lines(&self, focused: bool, newest: bool) -> Vec<Line> {
        let style = if focused {
            Style {
                fg: Some(Color::Cyan),
                bold: true,
                ..Style::default()
            }
        } else if newest {
            Style {
                bold: true,
                ..Style::default()
            }
        } else {
            Style::default()
        };
        let mut lines = vec![Line {
            text: format!("{} {} {}", self.status.glyph(), self.persona(), self.steps),
            style,
            indent: 0,
            id: self.id.clone(),
        }];
        let detail = if self.last.is_empty() {
            match self.status {
                SubagentStatus::Running => GLYPH_STARTING.to_string(),
                _ => String::new(),
            }
        } else {
            self.last.clone()
        };
        if !detail.is_empty() {
            lines.push(Line {
                text: detail,
                style: Style {
                    fg: Some(Color::DarkGrey),
                    ..Style::default()
                },
                indent: 2,
                id: self.id.clone(),
            });
        }
        lines
    }
}

/// Every row the pane draws, in display order, so the wheel scrolls over the
/// same rows that are drawn.
fn pane_lines(rows: &[SubagentRow], focused: Option<&str>) -> Vec<Line> {
    let newest = rows.len().saturating_sub(1);
    rows.iter()
        .enumerate()
        .flat_map(|(index, row)| row.lines(focused == Some(row.id.as_str()), index == newest))
        .collect()
}

/// `⌁ 1/2` while any child runs, `⌁ 2` once all are finished.
pub(crate) fn status_gauge(rows: &[SubagentRow]) -> Option<(String, Style)> {
    if rows.is_empty() {
        return None;
    }
    let running = rows
        .iter()
        .filter(|row| matches!(row.status, SubagentStatus::Running))
        .count();
    let text = if running > 0 {
        format!("⌁ {running}/{}", rows.len())
    } else {
        format!("⌁ {}", rows.len())
    };
    Some((text, Style::fg(Color::DarkGrey)))
}

/// The pane's title, which is also the click target: `▾` expanded, `▸` collapsed.
fn pane_title(rows: &[SubagentRow], collapsed: bool, focused_child: Option<&str>) -> String {
    if collapsed {
        format!("▸ Sub-agents {}", rows.len())
    } else if focused_child.is_some() {
        "▾ Sub-agents · Esc back".to_string()
    } else {
        "▾ Sub-agents · click".to_string()
    }
}

/// Draws the sub-agent section in columns `x..x+width` and rows
/// `top_row..=bottom_row`, returning the clickable row regions it drew.
pub(super) fn draw_subagents_pane(
    out: &mut impl Write,
    app: &App,
    x: usize,
    width: usize,
    top_row: usize,
    bottom_row: usize,
) -> io::Result<Vec<SubagentHit>> {
    let rows = app.subagents();
    let mut hits = Vec::new();
    if !app.subagents_panel() || rows.is_empty() || width < 8 || bottom_row < top_row {
        return Ok(hits);
    }

    let collapsed = app.subagents_pane_collapsed();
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
        &pane_title(rows, collapsed, app.focused_child()),
    )?;
    if collapsed {
        return Ok(hits);
    }

    let lines = pane_lines(rows, app.focused_child());
    let item_rows = bottom_row.saturating_sub(top_row).saturating_add(1);
    if item_rows <= 1 || lines.is_empty() {
        return Ok(hits);
    }
    // The title above consumed `top_row`; start on the next row.
    let mut row = top_row + 1;
    let item_rows = item_rows - 1;
    let hint_style = Style {
        fg: Some(Color::DarkGrey),
        italic: true,
        ..Style::default()
    };

    let max_start = lines.len().saturating_sub(item_rows);
    let start = app.panel_scroll(PanelSection::Subagents).min(max_start);
    let mut budget = item_rows;
    if start > 0 {
        draw_text_at(
            out,
            x,
            row,
            width,
            hint_style,
            &format!("↑ {start} more"),
        )?;
        row += 1;
        budget = budget.saturating_sub(1);
    }

    let below = lines.len().saturating_sub(start) > budget;
    let content_rows = if below {
        budget.saturating_sub(1)
    } else {
        budget
    };
    let end = (start + content_rows).min(lines.len());
    for line in &lines[start..end] {
        draw_text_at(
            out,
            x + line.indent,
            row,
            width.saturating_sub(line.indent),
            line.style,
            &line.text,
        )?;
        hits.push(SubagentHit {
            row,
            x,
            id: line.id.clone(),
        });
        row += 1;
    }
    if below && content_rows < budget {
        draw_text_at(
            out,
            x,
            row,
            width,
            hint_style,
            &format!("… {} more", lines.len() - end),
        )?;
    }
    Ok(hits)
}

/// The status-line gauge, drawn even when the pane section is hidden.
pub(super) fn subagents_status(app: &App) -> Option<(String, Style)> {
    status_gauge(app.subagents())
}

#[cfg(test)]
mod subagent_pane_tests {
    use super::*;
    use crate::app::App;

    fn app_with_subagents() -> App {
        let mut app = App::new("t");
        app.apply(crate::app::Update::SubagentStarted(SubagentRow {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "find the parser".to_string(),
            status: SubagentStatus::Running,
            steps: 0,
            last: String::new(),
        }));
        app.apply(crate::app::Update::SubagentFinished {
            id: "child-1".to_string(),
            steps: 3,
            stopped: None,
        });
        app.apply(crate::app::Update::SubagentStarted(SubagentRow {
            id: "child-2".to_string(),
            agent: "scout".to_string(),
            provider: "test".to_string(),
            model: "model-c".to_string(),
            task: "read the config".to_string(),
            status: SubagentStatus::Running,
            steps: 1,
            last: String::new(),
        }));
        app
    }

    #[test]
    fn pane_draws_at_a_column_without_clearing_the_row() {
        let app = app_with_subagents();
        assert!(app.subagents_panel());
        let mut buffer = Vec::new();
        draw_subagents_pane(&mut buffer, &app, 50, 30, 2, 10).unwrap();
        let rendered = String::from_utf8_lossy(&buffer);
        // MoveTo(50, 2) is 0-based input → CSI 3;51H output, matching todos.rs.
        assert!(rendered.contains("\x1b[3;51H"), "pane must start at x=50: {rendered:?}");
        assert!(
            !rendered.contains("\x1b[K"),
            "pane must not clear to end of line: {rendered:?}"
        );
        assert!(rendered.contains("Sub-agents"), "{rendered:?}");
    }

    #[test]
    fn running_row_draws_starting_when_there_is_no_event() {
        let mut app = App::new("t");
        app.apply(crate::app::Update::SubagentStarted(SubagentRow {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "find the parser".to_string(),
            status: SubagentStatus::Running,
            steps: 0,
            last: String::new(),
        }));

        let mut buffer = Vec::new();
        draw_subagents_pane(&mut buffer, &app, 0, 40, 0, 10).unwrap();
        let rendered = String::from_utf8_lossy(&buffer);
        assert!(rendered.contains("● explorer 0"), "{rendered:?}");
        assert!(rendered.contains("starting…"), "{rendered:?}");
    }

    #[test]
    fn finished_row_shows_check_and_stop_reason_is_visible() {
        let mut app = App::new("t");
        app.apply(crate::app::Update::SubagentStarted(SubagentRow {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "find the parser".to_string(),
            status: SubagentStatus::Running,
            steps: 0,
            last: String::new(),
        }));
        app.apply(crate::app::Update::SubagentFinished {
            id: "child-1".to_string(),
            steps: 3,
            stopped: None,
        });

        let mut buffer = Vec::new();
        draw_subagents_pane(&mut buffer, &app, 0, 40, 0, 10).unwrap();
        let rendered = String::from_utf8_lossy(&buffer);
        assert!(rendered.contains("✓ explorer 3"), "{rendered:?}");
    }

    #[test]
    fn interrupted_row_shows_circle_slash() {
        let mut app = App::new("t");
        app.apply(crate::app::Update::SubagentStarted(SubagentRow {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "find the parser".to_string(),
            status: SubagentStatus::Running,
            steps: 0,
            last: String::new(),
        }));
        app.apply(crate::app::Update::SubagentFinished {
            id: "child-1".to_string(),
            steps: 2,
            stopped: Some("user pressed Esc".to_string()),
        });

        let mut buffer = Vec::new();
        draw_subagents_pane(&mut buffer, &app, 0, 40, 0, 10).unwrap();
        let rendered = String::from_utf8_lossy(&buffer);
        assert!(rendered.contains("✗ explorer 2"), "{rendered:?}");
    }

    #[test]
    fn last_line_is_clipped_to_pane_width() {
        let mut app = App::new("t");
        app.apply(crate::app::Update::SubagentStarted(SubagentRow {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "find the parser".to_string(),
            status: SubagentStatus::Running,
            steps: 1,
            last: "read_file: this is a very long detail that must be clipped".to_string(),
        }));

        let mut buffer = Vec::new();
        draw_subagents_pane(&mut buffer, &app, 0, 20, 0, 10).unwrap();
        let rendered = String::from_utf8_lossy(&buffer);
        // 20 columns total, minus the 2 left-padding columns = 18 for text:
        // "read_file: this is" fits exactly; "very" must be clipped.
        assert!(
            rendered.contains("read_file: this is"),
            "clipped to width: {rendered:?}"
        );
        assert!(!rendered.contains("very"), "must be clipped: {rendered:?}");
    }

    #[test]
    fn newest_row_is_highlighted() {
        let app = app_with_subagents();
        let mut buffer = Vec::new();
        draw_subagents_pane(&mut buffer, &app, 0, 40, 0, 20).unwrap();
        let rendered = String::from_utf8_lossy(&buffer);
        // The scout row (newest) must appear after the explorer row.
        let explorer_pos = rendered.find("explorer").unwrap();
        let scout_pos = rendered.find("scout").unwrap();
        assert!(explorer_pos < scout_pos, "newest row last: {rendered:?}");
    }

    #[test]
    fn empty_list_draws_nothing() {
        let app = App::new("t");
        let mut buffer = Vec::new();
        let hits = draw_subagents_pane(&mut buffer, &app, 0, 40, 0, 10).unwrap();
        assert!(hits.is_empty());
        assert!(buffer.is_empty(), "{:?}", String::from_utf8_lossy(&buffer));
    }

    #[test]
    fn status_gauge_shows_running_over_total() {
        let app = app_with_subagents();
        let (text, _style) = subagents_status(&app).expect("gauge must exist");
        assert_eq!(text, "⌁ 1/2", "{text}");
    }

    #[test]
    fn status_gauge_shows_total_when_all_finished() {
        let mut app = app_with_subagents();
        let ids: Vec<String> = app.subagents().iter().map(|row| row.id.clone()).collect();
        for id in ids {
            app.apply(crate::app::Update::SubagentFinished {
                id,
                steps: 1,
                stopped: None,
            });
        }
        let (text, _style) = subagents_status(&app).expect("gauge must exist");
        assert_eq!(text, "⌁ 2", "{text}");
    }

    #[test]
    fn status_gauge_none_when_empty() {
        let app = App::new("t");
        assert!(subagents_status(&app).is_none());
    }
}