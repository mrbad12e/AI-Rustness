use super::*;

impl Store {
    /// Memory is file-backed now; the store keeps this shim so a caller that only
    /// has a `Store` (the `/dream` pass, tests) can still reach the entries for a
    /// directory without threading a second handle through every signature.
    pub fn memories_for(&self, project: &str) -> Result<Vec<Memory>> {
        Ok(MemoryStore::new(project).all())
    }

    /// Cutoff timestamp `hours` in the past, in the same format the columns use.
    ///
    /// Computed by SQLite rather than in Rust so it compares exactly against the
    /// stored `created_at` of a *note*; a hand-rolled RFC3339 string would differ in
    /// sub-second digits and silently select nothing. Memory files use the same
    /// format (see `now_iso`) so the two still sort together.
    pub fn settle_cutoff_iso(&self, hours: i64) -> Result<String> {
        // `hours` is how long ago the cutoff sits, so it becomes a negative
        // modifier: 12 -> "-12 hours". Written explicitly rather than with a sign
        // flag (`{hours:+}` would emit "+12", selecting the future) and without
        // interpolating into a leading "-" (`--12 hours` parses as NULL).
        self.settle_cutoff_with_modifier(&format!("{} hours", -hours))
    }

    fn settle_cutoff_with_modifier(&self, modifier: &str) -> Result<String> {
        let cutoff: Option<String> = self.conn.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)",
            params![modifier],
            |row| row.get(0),
        )?;
        cutoff.ok_or_else(|| {
            anyhow::anyhow!("SQLite could not compute a cutoff from modifier '{modifier}'")
        })
    }
}

