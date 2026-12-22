//! The progress bar the TODO and decisions panes both head their list with.

/// Width of the bar drawn beside the count.
const BAR_WIDTH: usize = 20;

/// A `[#####-----] 5/10 (50%)` row, sized to `width` display columns.
#[derive(Clone, Copy)]
pub(super) struct ProgressBar {
    completed: usize,
    total: usize,
}

impl ProgressBar {
    pub(super) fn new(completed: usize, total: usize) -> Self {
        Self { completed, total }
    }

    /// The bar at its full width, or the largest that still fits `width`.
    /// Blank for an empty list: a skewed snapshot must not draw a bar at all.
    pub(super) fn row(&self, width: usize) -> String {
        if self.total == 0 {
            return String::new();
        }
        let ratio = self.completed as f64 / self.total as f64;
        let percent = (ratio * 100.0).round() as usize;
        let suffix = format!(" {}/{} ({}%)", self.completed, self.total, percent);
        let bar = width.saturating_sub(suffix.len() + 2).clamp(1, BAR_WIDTH);
        let filled = ((ratio * bar as f64).round() as usize).min(bar);
        format!(
            "[{}{}]{}",
            "#".repeat(filled),
            "-".repeat(bar - filled),
            suffix
        )
    }
}
