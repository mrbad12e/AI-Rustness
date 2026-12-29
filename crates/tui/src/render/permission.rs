//! Permission prompt: a tool call is waiting on an `ask` rule.
//!
//! The prompt is a band docked above the composer, the way the decision prompt
//! is, so it shares the screen with the transcript instead of covering it with a
//! box. It is the only place an answer can be taken while it is open, so a `y`
//! cannot accidentally land in the chat input.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::PermissionPrompt;
use crate::markdown::{Span, Style};

use super::draw_spans;
use super::wrap::{spans_width, wrap_spans};

/// The keys row, spelled out.
const KEYS: &str =
    "[y] allow once   [a] allow for this session   [p] allow for this project   [n] deny";
/// The same four answers when the terminal cannot hold the full row. Shortening
/// it beats clipping it: `[n] deny` is the last cell of `KEYS`, so a clip would
/// drop exactly the answer that refuses the call.
const KEYS_NARROW: &str = "[y] once  [a] session  [p] project  [n] deny";

/// One drawn line: its text and the style the whole line shares.
type Line = (String, Style);

impl PermissionPrompt {
    /// The call being asked about: one logical line, wrapped at draw time.
    fn header(&self) -> Line {
        (
            format!(" ! Permission required · {}: {}", self.tool, self.summary),
            Style {
                fg: Some(Color::AnsiValue(16)),
                bg: Some(Color::AnsiValue(221)),
                bold: true,
                ..Style::default()
            },
        )
    }

    /// What `a` would store, when that is more than the line above.
    fn grant(&self) -> Option<Line> {
        if self.grant.is_empty() || self.grant == self.summary {
            return None;
        }
        Some((
            format!("  allow for this session: {}", self.grant),
            Style::fg(Color::AnsiValue(252)),
        ))
    }

    /// The interpreter warning.
    fn warning(&self) -> Option<Line> {
        if self.warning.is_empty() {
            return None;
        }
        Some((
            format!("  warning: {}", self.warning),
            Style::fg(Color::Yellow),
        ))
    }

    /// The keys row, in the widest spelling that fits `width`.
    fn keys(&self, width: usize) -> Line {
        let style = Style {
            bold: true,
            ..Style::fg(Color::AnsiValue(231))
        };
        if spans_width(&[Span::new(KEYS, style)]) <= width {
            (KEYS.to_string(), style)
        } else {
            (KEYS_NARROW.to_string(), style)
        }
    }

    /// Wraps one logical line to `width`. Wrapping, not clipping: a long command
    /// is exactly the case that asks for a permission, and its tail is the part
    /// being approved.
    fn wrap(&self, line: Line, width: usize) -> Vec<Line> {
        let (text, style) = line;
        let mut wrapped = Vec::new();
        wrap_spans(
            &[Span::new(text, style)],
            width,
            &[],
            &[],
            Style::default(),
            &mut wrapped,
        );
        wrapped
            .into_iter()
            .map(|line| (line.text(), style))
            .collect()
    }

    /// The band's lines at `width`, top to bottom, within a `rows` budget.
    ///
    /// The natural order is the call, what `a` would grant, the warning, and the
    /// keys. Two rows are never traded away — the first line, which names the
    /// call, and the keys — because a band that cannot say what it is asking
    /// about, or show `[n]`, is worse than no band at all.
    ///
    /// What a short terminal gives up, in order: the grant detail, then the tail
    /// of a long command, then the grant detail's own wrapped tail. The warning
    /// outranks both. It is the line that says allowing this call reaches
    /// further than the command being read, so covering it up to make room for
    /// more of the command would invert the point of asking.
    fn lines(&self, width: usize, rows: usize) -> (Vec<Line>, bool) {
        if rows == 0 {
            return (Vec::new(), false);
        }
        let width = width.max(1);
        let mut header = self.wrap(self.header(), width);
        let first = header.remove(0);
        let grant = self.wrap_optional(self.grant(), width).unwrap_or_default();
        let warning = self
            .wrap_optional(self.warning(), width)
            .unwrap_or_default();

        let mut budget = rows.saturating_sub(2);
        let cache = self
            .cache
            .map(|text| {
                text.lines()
                    .enumerate()
                    .flat_map(|(index, line)| {
                        self.wrap(
                            (
                                line.into(),
                                Style {
                                    bold: index == 0,
                                    ..Style::fg(Color::Yellow)
                                },
                            ),
                            width,
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let show_cache = !cache.is_empty() && cache.len() + warning.len() <= budget;
        if show_cache {
            budget -= cache.len();
        }
        let warn_n = warning.len().min(budget);
        budget -= warn_n;
        let tail_n = header.len().min(budget);
        budget -= tail_n;
        let grant_n = grant.len().min(budget);

        let mut lines = vec![first];
        lines.extend(header.drain(..tail_n));
        lines.extend(warning.into_iter().take(warn_n));
        lines.extend(grant.into_iter().take(grant_n));
        if show_cache {
            lines.extend(cache);
        }
        lines.push(self.keys(width));
        lines.truncate(rows);
        (lines, show_cache)
    }

    /// Wraps an optional logical line, keeping `None` as "there is nothing to
    /// say" rather than an empty list.
    fn wrap_optional(&self, line: Option<Line>, width: usize) -> Option<Vec<Line>> {
        line.map(|line| self.wrap(line, width))
    }

    /// How many rows the band wants at `width`, so the frame reserves exactly
    /// the space the draw uses and the transcript shrinks instead of being
    /// painted over.
    pub(super) fn height(&self, width: usize) -> usize {
        self.lines(width, usize::MAX).0.len()
    }

    /// Draws the band from row `top`, one wrapped line per row, within `rows`.
    pub(super) fn draw(
        &self,
        out: &mut impl Write,
        width: usize,
        top: usize,
        rows: usize,
    ) -> io::Result<()> {
        if rows == 0 {
            return Ok(());
        }
        self.cache_visible.set(false);
        let (lines, visible) = self.lines(width, rows);
        for (row, (mut text, mut style)) in lines.into_iter().enumerate() {
            // Fill the entire band in terminal cells, including wide file names.
            style.bg.get_or_insert(Color::AnsiValue(235));
            let padding = width.saturating_sub(super::text_width(&text));
            text.push_str(&" ".repeat(padding));
            draw_spans(out, top + row, width.max(1), &[Span::new(text, style)])?;
        }
        self.cache_visible.set(visible);
        Ok(())
    }
}
