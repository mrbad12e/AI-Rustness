//! Docked TODO pane: the model's plan, shown beside the transcript.
//!
//! The pane is ambient while the model has a list (`TodosPane::Auto`), not a
//! modal: it shares the screen with the transcript instead of covering it. One
//! row per item with a completion box and the handle `todo_list` prints, so the
//! same ids can be pasted back into `todo_toggle`. A progress bar heads the
//! list: watching a long task advance is the point, and a "3/8" count answers
//! "how much is left" faster than counting boxes.
//!
//! Below the width breakpoint the pane is skipped and the status-line gauge is
//! the fallback.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::{App, PanelSection, TodoRow};
use crate::markdown::Style;

use super::draw_text_at;
use super::wrap::text_width;

/// Width of the progress bar drawn beside the count.
const BAR_WIDTH: usize = 20;

/// One owner's slice of the list, in the order its items first appeared.
struct Group<'a> {
    owner: &'a str,
    label: &'a str,
    items: Vec<&'a TodoRow>,
    completed: usize,
    total: usize,
}

/// Split the list into owner groups, with the presented session's group first.
///
/// Items arrive newest-first overall, so grouping preserves that within each
/// owner. A single group is drawn flat (the historical look); two or more get a
/// header so an explorer's checklist cannot be mistaken for the leader's plan.
fn groups(todos: &crate::app::Todos) -> Vec<Group<'_>> {
    let mut grouped: Vec<Group<'_>> = Vec::new();
    for item in &todos.items {
        let index = match grouped.iter().position(|group| group.owner == item.owner) {
            Some(index) => index,
            None => {
                grouped.push(Group {
                    owner: &item.owner,
                    label: &item.owner_label,
                    items: Vec::new(),
                    completed: 0,
                    total: 0,
                });
                grouped.len() - 1
            }
        };
        let group = &mut grouped[index];
        group.items.push(item);
        group.total += 1;
        if item.completed {
            group.completed += 1;
        }
    }
    if let Some(main) = &todos.main_owner
        && let Some(index) = grouped.iter().position(|group| group.owner == main)
    {
        let main_group = grouped.remove(index);
        grouped.insert(0, main_group);
    }
    grouped
}

/// A group's display name, falling back to a short id for a snapshot that
/// predates owner labels.
fn group_label(group: &Group<'_>) -> String {
    if !group.label.is_empty() {
        return group.label.to_string();
    }
    if group.owner.is_empty() {
        return String::new();
    }
    group.owner.chars().take(8).collect()
}

/// Draws the pane in columns `x..x+width` and rows `top_row..=bottom_row`.
///
/// It writes at an explicit column and never clears, so the transcript beside it
/// is untouched. Callers clap the geometry for the transcript-only rows (the
/// title and status line span the full terminal).
pub(super) fn draw_todos_pane(
    out: &mut impl Write,
    app: &App,
    x: usize,
    width: usize,
    top_row: usize,
    bottom_row: usize,
) -> io::Result<()> {
    let todos = app.todos();
    // `total == 0` means there is nothing to describe. A skewed snapshot with
    // items but a zero total must not draw a bare title and a blank progress
    // row; treating it as empty is the same choice `/memory`'s test pins for the
    // modal's old empty state.
    if todos.total == 0 || width < 8 || bottom_row < top_row {
        return Ok(());
    }

    // The title and bar describe the session being presented. A child running
    // alongside it has its own group and must not move the leader's count.
    // The marker is also the click target: `▾` expanded, `▸` collapsed.
    let collapsed = app.todos_pane_collapsed();
    let marker = if collapsed { '▸' } else { '▾' };
    let progress = todos.main_done_of();
    let title = match progress {
        Some((completed, total)) => format!("{marker} TODOs {completed}/{total}"),
        None => format!("{marker} TODOs"),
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

    // Collapsed to the title: the count stays visible, and clicking the title
    // expands it again.
    if collapsed {
        return Ok(());
    }

    let mut row = top_row + 1;
    if let Some((completed, total)) = progress
        && row <= bottom_row
    {
        // The full 20-column bar where it fits; shrink it only for the narrow
        // pane widths where the fixed bar would clip the count.
        let full = progress_row(completed, total);
        let progress = if text_width(&full) <= width {
            full
        } else {
            progress_row_fitted(completed, total, width)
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

    let grouped = groups(todos);
    let multi = grouped.len() > 1;

    // A flat list lets the wheel scroll the same rows that are drawn, so a
    // grouped list scrolls over its owner headers too instead of skipping them.
    enum Line<'a> {
        Header(&'a Group<'a>),
        Item(&'a TodoRow),
    }
    let mut lines: Vec<Line<'_>> = Vec::new();
    for group in &grouped {
        if multi {
            lines.push(Line::Header(group));
        }
        for item in &group.items {
            lines.push(Line::Item(item));
        }
    }
    if lines.is_empty() {
        return Ok(());
    }

    let stored = app.panel_scroll(PanelSection::Todos);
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
        match line {
            Line::Header(group) => {
                let header = format!(
                    "▸ {} {}/{}",
                    group_label(group),
                    group.completed,
                    group.total
                );
                draw_text_at(
                    out,
                    x,
                    row,
                    width,
                    Style {
                        fg: Some(Color::DarkGrey),
                        bold: true,
                        ..Style::default()
                    },
                    &header,
                )?;
            }
            Line::Item(item) => {
                let box_char = if item.completed { '☑' } else { '☐' };
                draw_text_at(
                    out,
                    x,
                    row,
                    width,
                    Style::default(),
                    &format!("{} {}  {}", box_char, item.id, item.title),
                )?;
            }
        }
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
/// The pane can be as narrow as 22 content columns, where the fixed 20-column
/// bar plus the count would be clipped.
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

/// The status-line gauge: `todos 3/8` in the same dim style as the mode flags,
/// green once everything is done. Drawn even when the pane is hidden, so the
/// narrow-terminal fallback and a user-hidden pane still report progress.
pub(super) fn todos_status(app: &App) -> Option<(String, Style)> {
    let todos = app.todos();
    // The gauge is the presented session's progress. A child's plan has its own
    // group in the pane and must not inflate the leader's count.
    let (completed, total) = todos.main_done_of()?;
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
    use crate::app::{App, TodosPane};
    use crate::render::wrap::text_width;

    fn app_with_todos() -> App {
        let mut app = App::new("t");
        let snapshot = format!(
            r#"{{"items":[{{"id":"aaaa1111","title":"first","completed":true}},{{"id":"bbbb2222","title":"second","completed":false}}],"total":2,"active":1,"completed":1}}"#
        );
        app.apply(crate::app::Update::Todos(
            crate::app::Todos::from_json(&snapshot).expect("snapshot"),
        ));
        app
    }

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
    fn progress_row_fitted_shrinks_to_the_pane_width() {
        let row = progress_row_fitted(1, 2, 22);
        assert_eq!(text_width(&row), 22, "{row}");
        assert!(row.contains("1/2 (50%)"), "{row}");
        assert_eq!(progress_row_fitted(0, 0, 22), "");
    }

    #[test]
    fn progress_row_never_overflows_the_bar() {
        // More completed than total (stale snapshot) must not panic or widen.
        let row = progress_row(9, 4);
        assert_eq!(text_width(&row), text_width(&progress_row(4, 4)));
        assert!(row.contains("(225%)"), "{row}");
    }

    #[test]
    fn pane_draws_at_a_column_without_clearing_the_row() {
        // The transcript is drawn first; a pane that clears from column 0 would
        // erase it, and a pane that clears at all would wipe the separator.
        let app = app_with_todos();
        assert_eq!(app.todos_pane(), TodosPane::Auto);
        let mut buffer = Vec::new();
        draw_todos_pane(&mut buffer, &app, 50, 30, 2, 10).unwrap();
        let rendered = String::from_utf8_lossy(&buffer);
        assert!(rendered.contains("\x1b[3;51H"), "pane must start at x=50: {rendered:?}");
        assert!(
            !rendered.contains("\x1b[K"),
            "pane must not clear to end of line: {rendered:?}"
        );
        assert!(rendered.contains("TODOs 1/2"), "{rendered:?}");
        assert!(rendered.contains("☑ aaaa1111  first"), "{rendered:?}");
    }

    #[test]
    fn pane_labels_each_owner_when_more_than_one_has_items() {
        // The presented session's list heads the pane and owns the count; a
        // child's plan is a separate, labelled group instead of merging into it.
        let mut app = App::new("t");
        let snapshot = r#"{"items":[
            {"id":"aaaa1111","title":"leader step","completed":false,"owner":"s1","owner_label":"leader"},
            {"id":"bbbb2222","title":"explorer step","completed":false,"owner":"s2","owner_label":"explorer"}
        ],"total":2,"active":2,"completed":0,"main_owner":"s1"}"#;
        app.apply(crate::app::Update::Todos(
            crate::app::Todos::from_json(snapshot).expect("snapshot"),
        ));

        let mut buffer = Vec::new();
        draw_todos_pane(&mut buffer, &app, 50, 30, 2, 12).unwrap();
        let rendered = String::from_utf8_lossy(&buffer);
        assert!(rendered.contains("TODOs 0/1"), "{rendered:?}");
        assert!(rendered.contains("leader 0/1"), "{rendered:?}");
        assert!(rendered.contains("explorer 0/1"), "{rendered:?}");
        assert!(rendered.contains("leader step"), "{rendered:?}");
        assert!(rendered.contains("explorer step"), "{rendered:?}");
    }

    #[test]
    fn pane_reports_a_truncated_list() {
        let mut app = App::new("t");
        let mut items = Vec::new();
        for index in 0..20 {
            items.push(format!(
                r#"{{"id":"id{index:08}","title":"task {index}","completed":false}}"#
            ));
        }
        let snapshot = format!(
            r#"{{"items":[{}],"total":20,"active":20,"completed":0}}"#,
            items.join(",")
        );
        app.apply(crate::app::Update::Todos(
            crate::app::Todos::from_json(&snapshot).expect("snapshot"),
        ));

        let mut buffer = Vec::new();
        draw_todos_pane(&mut buffer, &app, 50, 30, 2, 8).unwrap();
        let rendered = String::from_utf8_lossy(&buffer);
        assert!(rendered.contains("more"), "{rendered:?}");
    }

    #[test]
    fn pane_ignores_a_zero_total_snapshot() {
        // 3 items but total 0: the old title showed a bare " TODOs " over a blank
        // progress row. The pane must treat it as empty instead.
        let mut app = App::new("t");
        app.apply(crate::app::Update::Todos(crate::app::Todos {
            items: vec![crate::app::TodoRow {
                id: "aaaa1111".to_string(),
                title: "task".to_string(),
                completed: false,
                ..Default::default()
            }],
            total: 0,
            active: 0,
            completed: 0,
            ..Default::default()
        }));
        let mut buffer = Vec::new();
        draw_todos_pane(&mut buffer, &app, 50, 30, 2, 10).unwrap();
        assert!(buffer.is_empty(), "{:?}", String::from_utf8_lossy(&buffer));
    }
}
