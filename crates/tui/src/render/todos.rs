//! Docked TODO pane: the model's plan, shown beside the transcript.
//!
//! The pane is ambient while the model has a list, not a modal: it shares the
//! screen with the transcript instead of covering it. One entry per item with a
//! completion box and its title; the short handle is left off because the pane
//! is read by a human. A progress bar heads the list, and a title wraps onto
//! continuation rows indented under the box rather than losing its second half.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::{App, PanelSection, TodoRow, Todos};
use crate::markdown::{Span, Style};

use super::RenderedLine;
use super::draw_spans_at;
use super::draw_text_at;
use super::progress::ProgressBar;
use super::wrap::wrap_spans;

/// One owner's slice of the list, in queue order (oldest item first).
struct Group<'a> {
    owner: &'a str,
    label: &'a str,
    items: Vec<&'a TodoRow>,
    completed: usize,
    total: usize,
}

impl Todos {
    /// Owner groups, with the presented session's group first.
    fn groups(&self) -> Vec<Group<'_>> {
        let mut grouped: Vec<Group<'_>> = Vec::new();
        for item in self.items.iter().rev() {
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
        if let Some(main) = &self.main_owner
            && let Some(index) = grouped.iter().position(|group| group.owner == main)
        {
            let main_group = grouped.remove(index);
            grouped.insert(0, main_group);
        }
        grouped
    }

    /// The title row: `▾ TODOs 3/8`.
    fn title(&self, collapsed: bool) -> Option<String> {
        let marker = if collapsed { '▸' } else { '▾' };
        Some(match self.main_done_of() {
            Some((completed, total)) => format!("{marker} TODOs {completed}/{total}"),
            None => format!("{marker} TODOs"),
        })
    }

    /// Every row the pane draws for the list, in queue order.
    fn content_lines(&self, width: usize) -> Vec<RenderedLine> {
        let grouped = self.groups();
        let multi = grouped.len() > 1;
        let mut lines = Vec::new();
        for group in &grouped {
            if multi {
                lines.push(RenderedLine {
                    spans: vec![Span::new(
                        format!(
                            "▸ {} {}/{}",
                            group.display_name(),
                            group.completed,
                            group.total
                        ),
                        Style {
                            fg: Some(Color::DarkGrey),
                            bold: true,
                            ..Style::default()
                        },
                    )],
                });
            }
            for item in &group.items {
                let marker = if item.completed { "☑ " } else { "☐ " };
                let title = vec![Span::new(item.title.as_str(), Style::default())];
                wrap_spans(
                    &title,
                    width,
                    &[Span::new(marker, Style::default())],
                    &[Span::new("  ", Style::default())],
                    Style::default(),
                    &mut lines,
                );
            }
        }
        lines
    }

    /// Rows the pane occupies, which owner headers and wrapped titles make
    /// taller than the item count.
    pub(super) fn pane_height(&self, collapsed: bool, width: usize) -> usize {
        if self.total == 0 {
            return 0;
        }
        let mut rows = 1;
        if !collapsed {
            rows += 1;
            rows += self.content_lines(width).len();
        }
        rows
    }

    /// The status-line gauge, drawn even when the pane is hidden.
    pub(super) fn status(&self) -> Option<(String, Style)> {
        let (completed, total) = self.main_done_of()?;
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
}

impl Group<'_> {
    /// Falls back to a short id for a snapshot that predates owner labels.
    fn display_name(&self) -> String {
        if !self.label.is_empty() {
            return self.label.to_string();
        }
        if self.owner.is_empty() {
            return String::new();
        }
        self.owner.chars().take(8).collect()
    }
}

/// Draws the pane in columns `x..x+width` and rows `top_row..=bottom_row`,
/// writing at an explicit column so the transcript beside it is untouched.
pub(super) fn draw_todos_pane(
    out: &mut impl Write,
    app: &mut App,
    x: usize,
    width: usize,
    top_row: usize,
    bottom_row: usize,
) -> io::Result<()> {
    if width < 8 || bottom_row < top_row {
        return Ok(());
    }

    let collapsed = app.todos_pane_collapsed();
    let todos = app.todos();
    let title = todos.title(collapsed);
    let Some(title) = title.filter(|_| todos.total > 0) else {
        return Ok(());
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
        return Ok(());
    }

    let mut row = top_row + 1;
    if let Some((completed, total)) = todos.main_done_of()
        && row <= bottom_row
    {
        draw_text_at(
            out,
            x,
            row,
            width,
            Style::fg(Color::DarkGrey),
            &ProgressBar::new(completed, total).row(width),
        )?;
        row += 1;
    }

    let item_rows = bottom_row.saturating_sub(row).saturating_add(1);
    if item_rows == 0 {
        app.set_panel_max_scroll(PanelSection::Todos, 0);
        return Ok(());
    }

    let lines = todos.content_lines(width);
    let max_start = lines.len().saturating_sub(item_rows);
    app.set_panel_max_scroll(PanelSection::Todos, max_start);
    if lines.is_empty() {
        return Ok(());
    }

    let hint_style = Style {
        fg: Some(Color::DarkGrey),
        italic: true,
        ..Style::default()
    };
    let start = app.panel_scroll(PanelSection::Todos).min(max_start);
    let mut budget = item_rows;
    if start > 0 {
        draw_text_at(out, x, row, width, hint_style, &format!("↑ {start} more"))?;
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
        draw_spans_at(out, x, row, width, &line.spans)?;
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
    Ok(())
}

/// Rows the TODO section needs to draw every row of this snapshot.
pub(super) fn todos_pane_height(app: &App, width: usize) -> usize {
    app.todos().pane_height(app.todos_pane_collapsed(), width)
}

/// The status-line gauge for the TODO list.
pub(super) fn todos_status(app: &App) -> Option<(String, Style)> {
    app.todos().status()
}

#[cfg(test)]
mod todo_panel_tests {
    use super::*;
    use crate::app::App;
    use crate::render::progress::ProgressBar;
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
    fn progress_shows_the_count_and_percent() {
        // Any width past the bar's own fits the full 20-column bar.
        assert_eq!(
            ProgressBar::new(0, 4).row(40),
            "[--------------------] 0/4 (0%)"
        );
        assert_eq!(
            ProgressBar::new(2, 4).row(40),
            "[##########----------] 2/4 (50%)"
        );
        assert_eq!(
            ProgressBar::new(4, 4).row(40),
            "[####################] 4/4 (100%)"
        );
    }

    #[test]
    fn progress_is_blank_for_an_empty_list() {
        assert_eq!(ProgressBar::new(0, 0).row(20), "");
    }

    #[test]
    fn progress_shrinks_to_the_pane_width() {
        let row = ProgressBar::new(1, 2).row(22);
        assert_eq!(text_width(&row), 22, "{row}");
        assert!(row.contains("1/2 (50%)"), "{row}");
    }

    #[test]
    fn progress_never_overflows_the_bar() {
        // More completed than total (a stale snapshot) must not panic or widen.
        let row = ProgressBar::new(9, 4).row(40);
        assert_eq!(
            text_width(&row),
            text_width(&ProgressBar::new(4, 4).row(40))
        );
        assert!(row.contains("(225%)"), "{row}");
    }

    #[test]
    fn pane_draws_at_a_column_without_clearing_the_row() {
        // The transcript is drawn first; a pane that clears from column 0 would
        // erase it, and a pane that clears at all would wipe the separator.
        let mut app = app_with_todos();
        assert!(app.todos_panel());
        let mut buffer = Vec::new();
        draw_todos_pane(&mut buffer, &mut app, 50, 30, 2, 10).unwrap();
        let rendered = String::from_utf8_lossy(&buffer);
        assert!(
            rendered.contains("\x1b[3;51H"),
            "pane must start at x=50: {rendered:?}"
        );
        assert!(
            !rendered.contains("\x1b[K"),
            "pane must not clear to end of line: {rendered:?}"
        );
        assert!(rendered.contains("TODOs 1/2"), "{rendered:?}");
        // The id is the handle the model gets from `todo_list`, and it used to
        // eat 11 of the pane's columns.
        assert!(rendered.contains("☑ first"), "{rendered:?}");
        assert!(!rendered.contains("aaaa1111"), "no id column: {rendered:?}");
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
        draw_todos_pane(&mut buffer, &mut app, 50, 30, 2, 12).unwrap();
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
        draw_todos_pane(&mut buffer, &mut app, 50, 30, 2, 8).unwrap();
        let rendered = String::from_utf8_lossy(&buffer);
        assert!(rendered.contains("more"), "{rendered:?}");
    }

    #[test]
    fn pane_ignores_a_zero_total_snapshot() {
        // 3 items but total 0: the pane must treat it as empty instead of
        // drawing a bare title over a blank progress row.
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
        draw_todos_pane(&mut buffer, &mut app, 50, 30, 2, 10).unwrap();
        assert!(buffer.is_empty(), "{:?}", String::from_utf8_lossy(&buffer));
    }

    #[test]
    fn a_long_title_wraps_instead_of_being_clipped() {
        // A step described in a sentence is wider than a 22-column pane. It
        // must wrap (indented under the box) rather than lose its second half.
        let mut app = App::new("t");
        app.apply(crate::app::Update::Todos(
            crate::app::Todos::from_json(
                r#"{"items":[{"id":"aaaa1111","title":"wire the todo pane so long titles wrap under the box","completed":false}],"total":1,"active":1,"completed":0}"#,
            )
            .unwrap(),
        ));

        let mut buffer = Vec::new();
        draw_todos_pane(&mut buffer, &mut app, 0, 22, 0, 12).unwrap();
        let rendered = String::from_utf8_lossy(&buffer);
        assert!(rendered.contains("☐ wire the todo"), "{rendered:?}");
        assert!(rendered.contains("so long titles wrap"), "{rendered:?}");
        assert!(rendered.contains("under the box"), "{rendered:?}");
    }

    #[test]
    fn a_wrapped_list_reports_the_row_limit_for_the_wheel() {
        // The wheel clamps against what the frame drew, so a list that wraps to
        // more rows than it has items can still be scrolled to its end.
        let mut app = App::new("t");
        let items = (0..6)
            .map(|index| {
                format!(
                    r#"{{"id":"id{index:08}","title":"step {index} with a title long enough to need two rows","completed":false}}"#
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        app.apply(crate::app::Update::Todos(
            crate::app::Todos::from_json(&format!(
                r#"{{"items":[{items}],"total":6,"active":6,"completed":0}}"#
            ))
            .expect("snapshot"),
        ));

        let mut buffer = Vec::new();
        draw_todos_pane(&mut buffer, &mut app, 0, 22, 0, 6).unwrap();
        assert!(
            app.panel_scroll(crate::app::PanelSection::Todos) == 0,
            "nothing is scrolled before the wheel moves"
        );
        app.scroll_panel_section(crate::app::PanelSection::Todos, 100);
        assert!(app.panel_scroll(crate::app::PanelSection::Todos) > 6);
    }
}
