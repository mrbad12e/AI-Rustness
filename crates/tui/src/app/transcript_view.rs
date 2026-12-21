//! Where the transcript view sits while the buffer keeps changing underneath it.

/// How far a view is placed from the bottom of the transcript, and whether new
/// output should keep dragging it there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Placement {
    /// Pinned to the newest line.
    #[default]
    Bottom,
    /// Pinned to the oldest line.
    Top,
    /// The last visible row sits `offset` lines above the newest line.
    Offset { offset: usize },
}

/// A scroll position that survives the transcript moving underneath it.
///
/// An offset clamped against a scroll limit is not a stable description of a view
/// over a live transcript: a rewind, `/clear`, a session switch or the
/// `MAX_ENTRIES` drain all move the lines the reader was looking at, and the old
/// clamp used to snap the view back to the bottom. An anchored view therefore keeps
/// its distance from the *newest* line, which only new output can move, and the
/// frame clamps that distance against whatever the transcript can scroll today.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct TranscriptView {
    placement: Placement,
    /// A sentinel for [`Placement::Top`] that a frame clamps to the real
    /// transcript, so `Ctrl-Home` needs no knowledge of the transcript's size.
    top_sentinel: usize,
    /// The wrapped line count and terminal width of the last frame drawn, so the
    /// growth of the next one can be told from a resize.
    lines: usize,
    width: usize,
}

impl TranscriptView {
    /// A view that follows the bottom, which is where a fresh app starts.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Whether new output should keep the view pinned to the bottom.
    pub(crate) fn follows(&self) -> bool {
        matches!(self.placement, Placement::Bottom)
    }

    /// Lines scrolled up from the bottom, as last requested.
    ///
    /// Unclamped between frames on purpose: a wheel notch or a `Ctrl-Home` pressed
    /// before the next draw still reports what the reader asked for, and the frame
    /// clamps it on the way to the screen.
    pub(crate) fn scroll(&self) -> usize {
        match self.placement {
            Placement::Bottom => 0,
            Placement::Top => self.top_sentinel,
            Placement::Offset { offset } => offset,
        }
    }

    /// Scrolls up by `lines`, away from the bottom.
    pub(crate) fn scroll_up(&mut self, lines: usize) {
        match self.placement {
            Placement::Top => self.top_sentinel = self.top_sentinel.saturating_sub(lines),
            _ => self.place(self.scroll().saturating_add(lines)),
        }
    }

    /// Scrolls back down by `lines`, toward the bottom.
    pub(crate) fn scroll_down(&mut self, lines: usize) {
        match self.placement {
            Placement::Top => self.top_sentinel = self.top_sentinel.saturating_sub(lines),
            _ => self.place(self.scroll().saturating_sub(lines)),
        }
    }

    /// Pins the view to the newest line.
    pub(crate) fn to_bottom(&mut self) {
        self.placement = Placement::Bottom;
    }

    /// Requests the oldest line; the next frame clamps the sentinel.
    pub(crate) fn to_top(&mut self) {
        self.placement = Placement::Top;
        self.top_sentinel = usize::MAX / 2;
    }

    /// Drops the anchor when the transcript it pointed into goes away.
    pub(crate) fn reset(&mut self) {
        *self = Self::new();
    }

    /// Remembers the geometry the last frame measured, so growth can be told from a
    /// resize.
    pub(crate) fn record_frame(&mut self, lines: usize, width: usize) {
        self.lines = lines;
        self.width = width;
    }

    /// Carries an anchored view along with the transcript it is reading.
    ///
    /// `growth` is the number of wrapped lines the transcript gained since the last
    /// frame, measured at the same width. An offset that names a line from the
    /// bottom would point at different content once those lines arrive, so the view
    /// travels with them. A drain from the front is why growth is measured in lines
    /// rather than counted per entry: dropped entries are not a fixed number of
    /// lines.
    pub(crate) fn note_growth(&mut self, growth: usize) {
        match self.placement {
            Placement::Bottom => {}
            Placement::Top => self.top_sentinel = self.top_sentinel.saturating_add(growth),
            Placement::Offset { offset } => self.place(offset.saturating_add(growth)),
        }
        self.lines += growth;
    }

    /// Places the view for a frame whose transcript wrapped into `lines` lines
    /// drawn in `rows` display rows, and returns how far up from the bottom to draw
    /// it.
    pub(crate) fn settle(&mut self, lines: usize, rows: usize, width: usize) -> usize {
        let limit = lines.saturating_sub(rows);
        let offset = match self.placement {
            Placement::Bottom => 0,
            Placement::Top => {
                let offset = self.top_sentinel.min(limit);
                self.placement = Placement::Offset { offset };
                self.top_sentinel = 0;
                offset
            }
            Placement::Offset { offset } => offset.min(limit),
        };
        self.record_frame(lines, width);
        offset
    }

    /// The wrapped line count of the last frame drawn.
    pub(crate) fn lines(&self) -> usize {
        self.lines
    }

    /// The terminal width the last frame wrapped at.
    pub(crate) fn width(&self) -> usize {
        self.width
    }

    /// Turns an offset from the bottom into a placement, keeping the sentinel in
    /// step so a `Ctrl-Home` right after a clamped frame still asks for the top.
    fn place(&mut self, offset: usize) {
        self.placement = if offset == 0 {
            Placement::Bottom
        } else {
            Placement::Offset { offset }
        };
        if offset > 0 && offset >= self.top_sentinel {
            self.top_sentinel = usize::MAX / 2;
        }
    }
}
