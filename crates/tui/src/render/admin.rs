//! The administrative-request band: the model asked a human to do something the
//! harness cannot do itself.
//!
//! Docked above the composer in the same rows as the permission band, for the
//! same reasons: the transcript is not covered, and the keys cannot be typed
//! into the input by accident. It looks different on purpose — a yellow band and
//! the words \"administrative\" — because the answer is different: there is no
//! `allow for this session`, and what follows is a person performing the
//! operation themselves, not a permission being stored.
//!
//! The band has two phases. In the first the user decides whether to act; in the
//! second they report what happened. A row budget never trades away the line
//! that names the operation and the keys, exactly like the permission band: a
//! band that cannot say what it asks about, or how to dismiss it, is worse than
//! no band.

use std::io::{self, Write};

use crossterm::style::Color;

use crate::app::AdminPrompt;
use crate::markdown::{Span, Style};

use super::draw_spans;
use super::wrap::{spans_width, wrap_spans};

/// The first phase's keys.
const REVIEW_KEYS: &str = "[r] review and perform it   [n] deny";
/// The second phase's keys.
const WAIT_KEYS: &str = "[c] done   [f] attempted, failed   [Esc] cancel";
/// A `privileged` request, which the harness runs on approval.
const RUN_KEYS: &str = "[r] run it now   [n] deny";
/// The same rows when the terminal is too narrow for the full spelling.
const REVIEW_KEYS_NARROW: &str = "[r] review   [n] deny";
const WAIT_KEYS_NARROW: &str = "[c] done   [f] failed   [Esc] cancel";

/// One drawn line: its text and the style the whole line shares.
type Line = (String, Style);

impl AdminPrompt {
    /// The request, as one logical line.
    fn header(&self) -> Line {
        (
            format!(
                " ! ADMINISTRATIVE action requested · {}: {}",
                self.operation, self.target
            ),
            Style {
                fg: Some(Color::AnsiValue(16)),
                bg: Some(Color::AnsiValue(214)),
                bold: true,
                ..Style::default()
            },
        )
    }

    /// The model's reason, one line per source line.
    fn reason(&self) -> Vec<Line> {
        let style = Style::fg(Color::AnsiValue(252));
        self.reason
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| (format!("  reason: {line}"), style))
            .collect()
    }

    /// The line that says what an approval does *not* do.
    ///
    /// For a request the harness runs, the sentence is different on purpose: the
    /// user is not being asked to do the work, they are being asked to let this
    /// one command line run, and the sudo policy still has the last word.
    fn caution(&self) -> Line {
        if self.runs() {
            return (
                "  The harness runs this with `sudo -n`; only your sudo policy decides, the \
                 agent gets no shell, and this covers this one command."
                    .to_string(),
                Style::fg(Color::Yellow),
            );
        }
        (
            format!(
                "  You perform this yourself; the agent gets no privileged shell and no \
                 stored approval.{}",
                if self.reviewing() {
                    ""
                } else {
                    " This is the one request it covers."
                }
            ),
            Style::fg(Color::Yellow),
        )
    }

    /// The keys row, in the widest spelling that fits `width`.
    fn keys(&self, width: usize) -> Line {
        let style = Style {
            bold: true,
            ..Style::fg(Color::AnsiValue(231))
        };
        let (full, narrow) = if self.runs() {
            (RUN_KEYS, REVIEW_KEYS_NARROW)
        } else if self.reviewing() {
            (REVIEW_KEYS, REVIEW_KEYS_NARROW)
        } else {
            (WAIT_KEYS, WAIT_KEYS_NARROW)
        };
        if spans_width(&[Span::new(full, style)]) <= width {
            (full.to_string(), style)
        } else {
            (narrow.to_string(), style)
        }
    }

    /// Wraps one logical line to `width`.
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
    /// The first line (which names the request) and the keys are never traded
    /// away. What a short terminal gives up, in order: the reason's wrapped tail,
    /// then the nearby second line of the reason, then the caution — which is the
    /// last thing to go because it is what stops the user reading the band as a
    /// permission prompt.
    fn lines(&self, width: usize, rows: usize) -> Vec<Line> {
        if rows == 0 {
            return Vec::new();
        }
        let width = width.max(1);
        let mut header = self.wrap(self.header(), width);
        let first = header.remove(0);
        let reason: Vec<Line> = self
            .reason()
            .into_iter()
            .flat_map(|line| self.wrap(line, width))
            .collect();
        let caution = self.wrap(self.caution(), width);

        let mut budget = rows.saturating_sub(2);
        let caution_n = caution.len().min(budget);
        budget -= caution_n;
        let reason_n = reason.len().min(budget);
        budget -= reason_n;
        let tail_n = header.len().min(budget);

        let mut lines = vec![first];
        lines.extend(header.drain(..tail_n));
        lines.extend(reason.into_iter().take(reason_n));
        lines.extend(caution.into_iter().take(caution_n));
        lines.push(self.keys(width));
        lines.truncate(rows);
        lines
    }

    /// How many rows the band wants at `width`.
    pub(super) fn height(&self, width: usize) -> usize {
        self.lines(width, usize::MAX).len()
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
        for (row, (mut text, mut style)) in self.lines(width, rows).into_iter().enumerate() {
            style.bg.get_or_insert(Color::AnsiValue(235));
            let padding = width.saturating_sub(super::text_width(&text));
            text.push_str(&" ".repeat(padding));
            draw_spans(out, top + row, width.max(1), &[Span::new(text, style)])?;
        }
        Ok(())
    }
}
