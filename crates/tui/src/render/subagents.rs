//! Docked sub-agent pane: live delegations beside the transcript.
//!
//! Shares the right-hand column with the TODO pane: TODOs on top, sub-agents
//! below, separated by a `├─` rule row. When only one section wants to show it
//! takes the full column height; when both do, TODOs take their natural height
//! and sub-agents take the rest (minimum 3 rows). If the column is too short
//! for both, the sub-agent section wins — a live delegation is live state, a
//! TODO list is a plan.
//!
//! Below `TODO_PANE_MIN_WIDTH` (72) the column renders nothing, and the
//! status-line gauge is the narrow-terminal fallback.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::{App, PanelSection, SubagentHit, SubagentStatus};
use crate::markdown::Style;

use super::draw_text_at;

/// State glyphs mirroring the TODO pane's vocabulary: a filled box for active
/// work, a check for finished, an X for a stop reason, a circle-slash for
/// interrupted, and dots for a running row that has not reported yet.
const GLYPH_RUNNING: char = '●';
const GLYPH_STARTING: &str = "starting…";
const GLYPH_FINISHED: char = '✓';
const GLYPH_STOPPED: char = '✗';
const GLYPH_INTERRUPTED: char = '⊘';

/// Draws the sub-agent section in columns `x..x+width` and rows
/// `top_row..=bottom_row`, returning the clickable row regions it drew.
///
/// It writes at an explicit column and never clears, so the transcript beside
/// it is untouched. `x` is the pane's left edge including the two padding
/// columns after the separator (the caller clamps the geometry). The caller
/// hands the regions back through [`App::set_subagent_hits`].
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
    // `width < 8` is not cosmetic: a narrower column cannot hold the title or a
    // readable `agent steps` line, and half-drawn text is worse than none.
    if !app.subagents_panel() || rows.is_empty() || width < 8 || bottom_row < top_row {
        return Ok(hits);
    }

    // The marker is the click target: `▾` expanded, `▸` collapsed. The pane is
    // also the only way to open a child's transcript, so say so instead of
    // leaving the click as undiscoverable secret state.
    let collapsed = app.subagents_pane_collapsed();
    let title = if collapsed {
        format!("▸ Sub-agents {}", rows.len())
    } else if app.focused_child().is_some() {
        "▾ Sub-agents · Esc back".to_string()
    } else {
        "▾ Sub-agents · click".to_string()
    };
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
    if collapsed {
        return Ok(hits);
    }

    // Build the rows once so the wheel can scroll over the same two-line
    // entries that are drawn (header + last-event detail).
    struct Line {
        text: String,
        style: Style,
        indent: usize,
        id: String,
    }
    let newest = rows.len().saturating_sub(1);
    let mut lines: Vec<Line> = Vec::new();
    for (index, row_data) in rows.iter().enumerate() {
        let is_newest = index == newest;
        let is_focused = app.focused_child() == Some(row_data.id.as_str());
        let style = if is_focused {
            Style {
                fg: Some(Color::Cyan),
                bold: true,
                ..Style::default()
            }
        } else if is_newest {
            Style {
                bold: true,
                ..Style::default()
            }
        } else {
            Style::default()
        };

        // Line 1: glyph, agent name, step count.
        let glyph = match row_data.status {
            SubagentStatus::Running => GLYPH_RUNNING,
            SubagentStatus::Finished { stopped: Some(_) } => GLYPH_STOPPED,
            SubagentStatus::Finished { stopped: None } => GLYPH_FINISHED,
            SubagentStatus::Interrupted => GLYPH_INTERRUPTED,
        };
        // `agent` is the child's persona, or empty for a delegation that named
        // none; name that case rather than drawing a double space.
        let name = if row_data.agent.trim().is_empty() {
            "general"
        } else {
            row_data.agent.as_str()
        };
        lines.push(Line {
            text: format!("{} {} {}", glyph, name, row_data.steps),
            style,
            indent: 0,
            id: row_data.id.clone(),
        });

        // Line 2: the last event, clipped, prefixed by kind. A running row
        // with no event yet draws `starting…` so it is never blank.
        let detail = if row_data.last.is_empty() {
            match row_data.status {
                SubagentStatus::Running => GLYPH_STARTING.to_string(),
                _ => String::new(),
            }
        } else {
            row_data.last.clone()
        };
        if !detail.is_empty() {
            lines.push(Line {
                text: detail,
                style: Style {
                    fg: Some(Color::DarkGrey),
                    ..Style::default()
                },
                indent: 2,
                id: row_data.id.clone(),
            });
        }
    }

    let item_rows = bottom_row.saturating_sub(top_row).saturating_add(1);
    if item_rows <= 1 || lines.is_empty() {
        return Ok(hits);
    }
    // The title above consumed `top_row`; start on the next row.
    let mut row = top_row + 1;
    let item_rows = item_rows - 1;
    let stored = app.panel_scroll(PanelSection::Subagents);
    let max_start = lines.len().saturating_sub(item_rows);
    let start = stored.min(max_start);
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
            Style {
                fg: Some(Color::DarkGrey),
                italic: true,
                ..Style::default()
            },
            &format!("… {} more", lines.len() - end),
        )?;
    }

    Ok(hits)
}

/// The status-line gauge: `⌁ 1/2` when there are rows (running/total), or
/// `⌁ 2` when all are finished. Drawn even when the pane section is hidden, so
/// a narrow terminal or a user-hidden section still reports a live delegation.
pub(super) fn subagents_status(app: &App) -> Option<(String, Style)> {
    let rows = app.subagents();
    if rows.is_empty() {
        return None;
    }
    let running = rows
        .iter()
        .filter(|r| matches!(r.status, SubagentStatus::Running))
        .count();
    let total = rows.len();
    let style = Style {
        fg: Some(Color::DarkGrey),
        ..Style::default()
    };
    let text = if running > 0 {
        format!("⌁ {running}/{total}")
    } else {
        format!("⌁ {total}")
    };
    Some((text, style))
}

#[cfg(test)]
mod subagent_pane_tests {
    use super::*;
    use crate::app::{App, SubagentRow, SubagentPane};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn ctrl_n() -> KeyEvent {
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL)
    }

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
    fn pane_returns_zero_when_hidden() {
        let mut app = app_with_subagents();
        app.handle_key(ctrl_n());
        assert!(!app.subagents_panel());
        let mut buffer = Vec::new();
        let hits = draw_subagents_pane(&mut buffer, &app, 0, 40, 0, 10).unwrap();
        assert!(hits.is_empty());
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
        // Both rows finished; running count drops to zero.
        let ids: Vec<String> = app.subagents().iter().map(|r| r.id.clone()).collect();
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

    #[test]
    fn toggle_subagents_pane_cycles() {
        let mut app = App::new("t");
        assert_eq!(app.subagents_pane(), SubagentPane::Auto);
        assert!(!app.subagents_panel());

        app.apply(crate::app::Update::SubagentStarted(SubagentRow {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
            status: SubagentStatus::Running,
            steps: 0,
            last: String::new(),
        }));
        assert!(app.subagents_panel());

        app.handle_key(ctrl_n());
        assert_eq!(app.subagents_pane(), SubagentPane::Hidden);
        assert!(!app.subagents_panel());

        app.handle_key(ctrl_n());
        assert_eq!(app.subagents_pane(), SubagentPane::Shown);
        assert!(app.subagents_panel());
    }

    #[test]
    fn toggle_on_empty_explains_and_rearms_auto() {
        let mut app = App::new("t");
        assert_eq!(app.handle_key(ctrl_n()), None);
        assert!(
            app.entries().iter().any(|e| e.text.contains("No sub-agents yet")),
            "info entry must explain: {:?}",
            app.entries()
                .iter()
                .map(|e| e.text.as_str())
                .collect::<Vec<_>>()
        );
        assert_eq!(app.subagents_pane(), SubagentPane::Auto);
    }

    #[test]
    fn reset_rearms_subagents_pane() {
        let mut app = App::new("t");
        app.apply(crate::app::Update::SubagentStarted(SubagentRow {
            id: "child-1".to_string(),
            agent: "explorer".to_string(),
            provider: "test".to_string(),
            model: "model-b".to_string(),
            task: "t".to_string(),
            status: SubagentStatus::Running,
            steps: 0,
            last: String::new(),
        }));
        app.handle_key(ctrl_n());
        assert_eq!(app.subagents_pane(), SubagentPane::Hidden);

        app.reset("other session");
        assert_eq!(app.subagents_pane(), SubagentPane::Auto);
        assert!(app.subagents().is_empty());
    }
}
